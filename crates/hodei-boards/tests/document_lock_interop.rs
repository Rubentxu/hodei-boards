//! Cross-implementation lock characterization for document records.
//!
//! These tests need the pinned oracle executable and the oracle's Node
//! proper-lockfile installation. They are skipped unless the lab paths are
//! supplied through environment variables, so the offline workspace test run
//! keeps no dependency on the lab checkout.

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::locks::{
    acquire_content_record_lock, content_record_lock_name, content_record_lock_path,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = r#"project_name: "Document Lock Interop"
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

const MANAGED: &str = r#"---
id: doc-1
title: Original
type: guide
created_date: '2026-01-01'
updated_date: '2026-01-02'
tags: []
---
Original body
"#;

const PLAIN_FILE: &str = "---\ntitle: Manual\n---\nManual body\n";

fn project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-doclock-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(root.join("backlog/docs/notes")).expect("create docs dir");
    fs::create_dir_all(root.join("backlog/archive/docs")).expect("create archive dir");
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    fs::write(root.join("backlog/docs/doc-1 - Original.md"), MANAGED).expect("write managed");
    fs::write(root.join("backlog/docs/notes/Manual.md"), PLAIN_FILE).expect("write manual");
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

fn start_oracle_lock(
    node: &str,
    holder: &str,
    proper_lockfile: &str,
    project: &Path,
    target: &Path,
    lock_path: &Path,
    release_file: &Path,
) -> std::process::Child {
    let mut child = Command::new(node)
        .arg(holder)
        .arg(proper_lockfile)
        .arg(target)
        .arg(lock_path)
        .arg(release_file)
        .current_dir(project)
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn proper-lockfile holder");
    let mut line = String::new();
    {
        let stdout = child.stdout.as_mut().expect("holder stdout");
        let mut reader = BufReader::new(stdout);
        let read = reader.read_line(&mut line).expect("read holder line");
        assert!(read > 0 && line.trim() == "LOCKED", "holder line: {line:?}");
    }
    assert!(
        lock_path.is_dir(),
        "oracle lock directory must exist: {lock_path:?}"
    );
    child
}

fn release_oracle_lock(child: &mut std::process::Child, release_file: &Path, lock_path: &Path) {
    fs::write(release_file, "release").expect("write release sentinel");
    let status = child.wait().expect("wait holder");
    assert!(status.success(), "holder must release successfully");
    assert!(
        !lock_path.exists(),
        "oracle released lock dir must be removed: {lock_path:?}"
    );
}

#[test]
fn document_lock_interop_both_directions() {
    let oracle = std::env::var("HODEI_ORACLE_BIN").ok();
    let node = std::env::var("HODEI_NODE_BIN").ok();
    let proper_lockfile = std::env::var("HODEI_PROPER_LOCKFILE").ok();
    let holder = std::env::var("HODEI_LOCK_HOLDER").ok();
    let (Some(oracle), Some(node), Some(proper_lockfile), Some(holder)) =
        (oracle, node, proper_lockfile, holder)
    else {
        println!(
            "document_lock_interop=SKIP missing HODEI_ORACLE_BIN/HODEI_NODE_BIN/HODEI_PROPER_LOCKFILE/HODEI_LOCK_HOLDER"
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

    // Direction A: the oracle's proper-lockfile held on the managed document
    // lock (stable ID key) blocks a Rust document edit.
    let project_a = project("a");
    let doc_a = project_a.join("backlog/docs/doc-1 - Original.md");
    let lock_a = project_a.join("backlog/.locks/document-doc-1");
    let release_a = project_a.join("release.flag");
    let before_a = fs::read(&doc_a).expect("read doc A");
    let mut holder_a = start_oracle_lock(
        &node,
        &holder,
        &proper_lockfile,
        &project_a,
        &doc_a,
        &lock_a,
        &release_a,
    );
    let blocked_a = run_candidate(
        &project_a,
        &["doc", "update", "doc-1", "--title", "Blocked"],
    );
    assert_eq!(
        blocked_a.status.code(),
        Some(1),
        "oracle lock must block Rust edit"
    );
    assert!(
        stderr(&blocked_a).contains(
            "Edit failed: doc-1 is being modified by another process; retry if appropriate."
        ),
        "unexpected stderr: {}",
        stderr(&blocked_a)
    );
    assert_eq!(fs::read(&doc_a).expect("read blocked A"), before_a);
    release_oracle_lock(&mut holder_a, &release_a, &lock_a);
    let after_a = run_candidate(
        &project_a,
        &["doc", "update", "doc-1", "--title", "Released"],
    );
    assert!(after_a.status.success(), "stderr: {}", stderr(&after_a));
    let _ = fs::remove_dir_all(&project_a);

    // Direction B: a Rust lock on the same document ID blocks the oracle edit.
    let project_b = project("b");
    let doc_b = project_b.join("backlog/docs/doc-1 - Original.md");
    let backlog_b = project_b.join("backlog");
    let lock_b = content_record_lock_path(&backlog_b, "document", "doc-1");
    let before_b = fs::read(&doc_b).expect("read doc B");
    let guard_b = acquire_content_record_lock(&backlog_b, "document", "doc-1")
        .expect("acquire Rust document lock");
    assert!(
        lock_b.is_dir(),
        "Rust lock directory must exist: {lock_b:?}"
    );
    let blocked_b = run_oracle(
        &oracle,
        &project_b,
        &["doc", "update", "doc-1", "--title", "Blocked"],
    );
    assert_eq!(
        blocked_b.status.code(),
        Some(1),
        "Rust lock must block oracle edit"
    );
    assert!(
        stderr(&blocked_b).contains(
            "Edit failed: doc-1 is being modified by another process; retry if appropriate."
        ),
        "unexpected oracle stderr: {}",
        stderr(&blocked_b)
    );
    assert_eq!(fs::read(&doc_b).expect("read blocked B"), before_b);
    drop(guard_b);
    assert!(!lock_b.exists(), "Rust released lock dir must be removed");
    let after_b = run_oracle(
        &oracle,
        &project_b,
        &["doc", "update", "doc-1", "--title", "Released"],
    );
    assert!(
        after_b.status.success(),
        "oracle stderr: {}",
        stderr(&after_b)
    );
    let _ = fs::remove_dir_all(&project_b);

    // Direction C: ordinary Markdown files lock under the hashed file-path key,
    // so a held oracle lock blocks Rust edits through the ./ selector.
    let project_c = project("c");
    let manual_c = project_c.join("backlog/docs/notes/Manual.md");
    let lock_name = content_record_lock_name("document", "file:notes/Manual.md");
    let lock_c = project_c.join("backlog/.locks").join(&lock_name);
    let release_c = project_c.join("release.flag");
    let before_c = fs::read(&manual_c).expect("read manual C");
    let mut holder_c = start_oracle_lock(
        &node,
        &holder,
        &proper_lockfile,
        &project_c,
        &manual_c,
        &lock_c,
        &release_c,
    );
    let blocked_c = run_candidate(
        &project_c,
        &["doc", "update", "./notes/Manual.md", "--title", "Blocked"],
    );
    assert_eq!(
        blocked_c.status.code(),
        Some(1),
        "oracle file lock must block Rust edit"
    );
    assert!(
        stderr(&blocked_c)
            .contains("Edit failed: file:notes/Manual.md is being modified by another process"),
        "unexpected stderr: {}",
        stderr(&blocked_c)
    );
    assert_eq!(fs::read(&manual_c).expect("read blocked C"), before_c);
    release_oracle_lock(&mut holder_c, &release_c, &lock_c);
    let after_c = run_candidate(
        &project_c,
        &["doc", "update", "./notes/Manual.md", "--title", "Released"],
    );
    assert!(after_c.status.success(), "stderr: {}", stderr(&after_c));
    let _ = fs::remove_dir_all(&project_c);

    // Direction D: the Rust file-path lock blocks the oracle's ./ edit.
    let project_d = project("d");
    let manual_d = project_d.join("backlog/docs/notes/Manual.md");
    let backlog_d = project_d.join("backlog");
    let lock_d = content_record_lock_path(&backlog_d, "document", "file:notes/Manual.md");
    let before_d = fs::read(&manual_d).expect("read manual D");
    let guard_d = acquire_content_record_lock(&backlog_d, "document", "file:notes/Manual.md")
        .expect("acquire Rust file lock");
    assert!(
        lock_d.is_dir(),
        "Rust file lock directory must exist: {lock_d:?}"
    );
    let blocked_d = run_oracle(
        &oracle,
        &project_d,
        &["doc", "update", "./notes/Manual.md", "--title", "Blocked"],
    );
    assert_eq!(
        blocked_d.status.code(),
        Some(1),
        "Rust file lock must block oracle edit"
    );
    assert!(
        stderr(&blocked_d)
            .contains("Edit failed: file:notes/Manual.md is being modified by another process"),
        "unexpected oracle stderr: {}",
        stderr(&blocked_d)
    );
    assert_eq!(fs::read(&manual_d).expect("read blocked D"), before_d);
    drop(guard_d);
    assert!(
        !lock_d.exists(),
        "Rust released file lock dir must be removed"
    );
    let after_d = run_oracle(
        &oracle,
        &project_d,
        &["doc", "update", "./notes/Manual.md", "--title", "Released"],
    );
    assert!(
        after_d.status.success(),
        "oracle stderr: {}",
        stderr(&after_d)
    );
    let _ = fs::remove_dir_all(&project_d);

    println!(
        "document_lock_interop candidate={} oracle={} node={} proper_lockfile={}",
        env!("CARGO_BIN_EXE_hodei-boards"),
        oracle,
        node,
        proper_lockfile
    );
    println!("direction_a=PASS oracle_proper_lockfile_blocks_rust_document_edit lock=backlog/.locks/document-doc-1");
    println!(
        "direction_b=PASS rust_document_lock_blocks_oracle_edit lock=backlog/.locks/document-doc-1"
    );
    println!(
        "direction_c=PASS oracle_proper_lockfile_blocks_rust_file_edit key=file:notes/Manual.md"
    );
    println!("direction_d=PASS rust_file_lock_blocks_oracle_edit key=file:notes/Manual.md");
}
