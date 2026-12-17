//! Cross-implementation lock characterization (AC6).
//!
//! These tests need the pinned oracle executable and the oracle's Node
//! `proper-lockfile` installation. They are skipped unless the lab paths are
//! supplied through environment variables, so the offline workspace test run
//! keeps no dependency on the lab checkout.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::locks::{acquire_task_lock, sha256_hex};
use hodei_boards_backlog::{parse_task, ProjectContext};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = r#"project_name: "Lock Interop"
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

const TASK: &str = r#"---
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

const CONTENTION_MESSAGE: &str =
    "Edit failed: TASK-1 is being modified by another process; retry if appropriate.";

fn project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-lock-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(root.join("backlog/tasks")).expect("create tasks dir");
    fs::create_dir_all(root.join("backlog/archive/tasks")).expect("create archive dir");
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    fs::write(root.join("backlog/tasks/task-1 - Original.md"), TASK).expect("write task");
    root
}

fn run_candidate(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run candidate")
}

fn run_oracle(oracle: &str, project: &Path, args: &[&str]) -> Output {
    Command::new(oracle)
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run oracle")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn lock_interop_task_lock_both_directions() {
    let oracle = std::env::var("HODEI_ORACLE_BIN").ok();
    let node = std::env::var("HODEI_NODE_BIN").ok();
    let proper_lockfile = std::env::var("HODEI_PROPER_LOCKFILE").ok();
    let holder = std::env::var("HODEI_LOCK_HOLDER").ok();
    let (Some(oracle), Some(node), Some(proper_lockfile), Some(holder)) =
        (oracle, node, proper_lockfile, holder)
    else {
        println!(
            "lock_interop=SKIP missing HODEI_ORACLE_BIN/HODEI_NODE_BIN/HODEI_PROPER_LOCKFILE/HODEI_LOCK_HOLDER"
        );
        return;
    };
    assert!(
        Path::new(&oracle).is_file(),
        "oracle binary missing: {oracle}"
    );
    assert!(Path::new(&node).is_file(), "node binary missing: {node}");
    assert!(
        Path::new(&proper_lockfile).is_dir(),
        "proper-lockfile module missing: {proper_lockfile}"
    );
    assert!(
        Path::new(&holder).is_file(),
        "holder script missing: {holder}"
    );

    // Direction A: the oracle's proper-lockfile lock blocks a Rust edit.
    let project_a = project("a");
    let task_a = project_a.join("backlog/tasks/task-1 - Original.md");
    let lock_a = project_a.join("backlog/.locks/task-task-1");
    let release_a = project_a.join("release.flag");
    let before_a = fs::read(&task_a).expect("read task A");
    let mut holder_child = Command::new(&node)
        .arg(&holder)
        .arg(&proper_lockfile)
        .arg(&task_a)
        .arg(&lock_a)
        .arg(&release_a)
        .current_dir(&project_a)
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn proper-lockfile holder");
    let mut line = String::new();
    {
        let stdout = holder_child.stdout.as_mut().expect("holder stdout");
        let mut reader = BufReader::new(stdout);
        let read = reader.read_line(&mut line).expect("read holder line");
        assert!(read > 0 && line.trim() == "LOCKED", "holder line: {line:?}");
    }
    assert!(
        lock_a.is_dir(),
        "oracle lock directory must exist: {lock_a:?}"
    );

    let blocked_a = run_candidate(
        &project_a,
        &["task", "edit", "1", "--status", "In Progress"],
    );
    assert_eq!(
        blocked_a.status.code(),
        Some(1),
        "oracle lock must block Rust edit"
    );
    assert!(
        stderr(&blocked_a).contains(CONTENTION_MESSAGE),
        "unexpected stderr: {}",
        stderr(&blocked_a)
    );
    assert_eq!(fs::read(&task_a).expect("read blocked A"), before_a);

    fs::write(&release_a, "release").expect("write release sentinel");
    let holder_status = holder_child.wait().expect("wait holder");
    assert!(holder_status.success(), "holder must release successfully");
    assert!(!lock_a.exists(), "oracle released lock dir must be removed");

    let after_a = run_candidate(
        &project_a,
        &["task", "edit", "1", "--status", "In Progress"],
    );
    assert!(after_a.status.success(), "stderr: {}", stderr(&after_a));
    let text_a = fs::read_to_string(&task_a).expect("read released A");
    let parsed_a = parse_task(&text_a, Some(&task_a)).expect("parse released A");
    assert_eq!(parsed_a.status, "In Progress");
    let _ = fs::remove_dir_all(&project_a);

    // Direction B: a Rust lock blocks the oracle's task edit.
    let project_b = project("b");
    let task_b = project_b.join("backlog/tasks/task-1 - Original.md");
    let lock_b = project_b.join("backlog/.locks/task-task-1");
    let before_b = fs::read(&task_b).expect("read task B");
    let context = ProjectContext::open(&project_b).expect("open project");
    let guard = acquire_task_lock(&context, "TASK-1", &task_b).expect("acquire Rust lock");
    assert!(
        lock_b.is_dir(),
        "Rust lock directory must exist: {lock_b:?}"
    );

    let blocked_b = run_oracle(
        &oracle,
        &project_b,
        &["task", "edit", "1", "--status", "In Progress"],
    );
    assert_eq!(
        blocked_b.status.code(),
        Some(1),
        "Rust lock must block oracle edit"
    );
    assert!(
        stderr(&blocked_b).contains(CONTENTION_MESSAGE),
        "unexpected oracle stderr: {}",
        stderr(&blocked_b)
    );
    assert_eq!(fs::read(&task_b).expect("read blocked B"), before_b);
    drop(guard);
    assert!(!lock_b.exists(), "Rust released lock dir must be removed");

    let after_b = run_oracle(
        &oracle,
        &project_b,
        &["task", "edit", "1", "--status", "In Progress"],
    );
    assert!(
        after_b.status.success(),
        "oracle stderr: {}",
        stderr(&after_b)
    );
    assert!(stdout(&after_b).contains("Updated task TASK-1"));
    let text_b = fs::read_to_string(&task_b).expect("read released B");
    let parsed_b = parse_task(&text_b, Some(&task_b)).expect("parse released B");
    assert_eq!(parsed_b.status, "In Progress");
    let _ = fs::remove_dir_all(&project_b);

    // Direction C: the Rust heartbeat keeps the lock fresh past the upstream
    // stale interval, so proper-lockfile does not reclaim it while held.
    let project_c = project("c");
    let task_c = project_c.join("backlog/tasks/task-1 - Original.md");
    let before_c = fs::read(&task_c).expect("read task C");
    let context_c = ProjectContext::open(&project_c).expect("open project C");
    let guard_c = acquire_task_lock(&context_c, "TASK-1", &task_c).expect("acquire long Rust lock");
    thread::sleep(Duration::from_millis(11_000));
    let blocked_c = run_oracle(
        &oracle,
        &project_c,
        &["task", "edit", "1", "--status", "In Progress"],
    );
    assert_eq!(
        blocked_c.status.code(),
        Some(1),
        "heartbeat must keep the Rust lock fresh beyond the stale interval"
    );
    assert!(
        stderr(&blocked_c).contains(CONTENTION_MESSAGE),
        "unexpected oracle stderr: {}",
        stderr(&blocked_c)
    );
    assert_eq!(fs::read(&task_c).expect("read blocked C"), before_c);
    drop(guard_c);
    let after_c = run_oracle(
        &oracle,
        &project_c,
        &["task", "edit", "1", "--status", "In Progress"],
    );
    assert!(
        after_c.status.success(),
        "oracle stderr: {}",
        stderr(&after_c)
    );
    let parsed_c = parse_task(
        &fs::read_to_string(&task_c).expect("read released C"),
        Some(&task_c),
    )
    .expect("parse released C");
    assert_eq!(parsed_c.status, "In Progress");
    let _ = fs::remove_dir_all(&project_c);

    // Direction D: an aged Rust lock is reclaimed by the oracle's stale
    // recovery. The oracle's confirmed update survives, the stale holder's
    // release does not delete the new owner's lock, and a stale expected
    // revision is rejected without overwriting the oracle update.
    let project_d = project("d");
    let task_d = project_d.join("backlog/tasks/task-1 - Original.md");
    let lock_d = project_d.join("backlog/.locks/task-task-1");
    let before_d = fs::read(&task_d).expect("read task D");
    let stale_revision = sha256_hex(&before_d);
    let context_d = ProjectContext::open(&project_d).expect("open project D");
    let guard_d =
        acquire_task_lock(&context_d, "TASK-1", &task_d).expect("acquire stale Rust lock");
    let aged = SystemTime::now() - Duration::from_secs(15);
    fs::File::open(&lock_d)
        .expect("open Rust lock D")
        .set_modified(aged)
        .expect("age Rust lock D");
    let reclaimed = run_oracle(
        &oracle,
        &project_d,
        &["task", "edit", "1", "--status", "In Progress"],
    );
    assert!(
        reclaimed.status.success(),
        "oracle must reclaim the stale Rust lock: {}",
        stderr(&reclaimed)
    );
    let oracle_bytes = fs::read(&task_d).expect("read oracle update");
    assert_ne!(oracle_bytes, before_d, "oracle update must be written");
    let new_owner =
        acquire_task_lock(&context_d, "TASK-1", &task_d).expect("acquire new owner lock");
    assert!(lock_d.is_dir(), "new owner lock must exist");
    drop(guard_d);
    assert!(
        lock_d.is_dir(),
        "stale holder release must not remove the new owner lock"
    );
    drop(new_owner);
    assert!(!lock_d.exists(), "new owner must release its own lock");
    let stale_edit = run_candidate(
        &project_d,
        &[
            "task",
            "edit",
            "1",
            "--expected-revision",
            &stale_revision,
            "--status",
            "Done",
        ],
    );
    assert_eq!(
        stale_edit.status.code(),
        Some(1),
        "stale revision must be rejected after the oracle update"
    );
    assert!(
        stderr(&stale_edit)
            .contains("Task TASK-1 has changed. Refresh and discard your edits before saving."),
        "unexpected stale edit stderr: {}",
        stderr(&stale_edit)
    );
    assert_eq!(
        fs::read(&task_d).expect("read task D after stale edit"),
        oracle_bytes,
        "the oracle confirmed update must remain intact"
    );
    let _ = fs::remove_dir_all(&project_d);

    println!(
        "lock_interop candidate={} oracle={} node={} proper_lockfile={}",
        env!("CARGO_BIN_EXE_hodei-boards"),
        oracle,
        node,
        proper_lockfile
    );
    println!(
        "direction_a=PASS oracle_proper_lockfile_blocks_rust_edit lock=backlog/.locks/task-task-1"
    );
    println!("direction_b=PASS rust_lock_blocks_oracle_edit lock=backlog/.locks/task-task-1");
    println!(
        "direction_c=PASS rust_heartbeat_keeps_lock_fresh_beyond_stale_interval hold_ms=11000"
    );
    println!(
        "direction_d=PASS oracle_reclaims_stale_rust_lock_and_stale_holder_cannot_delete_new_owner_lock"
    );
}
