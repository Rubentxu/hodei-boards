//! Integration tests for the HDB-11 milestone write fencing.
//!
//! A milestone file is a planning record: every writer must run under the
//! identity lock of the milestone and must never truncate the file. These
//! tests reproduce a failed write deterministically with a file size limit of
//! zero, the same mechanism the independent verification used.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::locks::content_record_lock_path;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Milestone Fencing\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n";
const MILESTONE: &str =
    "---\nid: m-0\ntitle: \"Release Uno\"\n---\n\n## Description\n\nMilestone: Release Uno\n";

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb11-fencing-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    root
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

/// Runs the CLI with a zero file size limit, so every write to a regular file
/// fails with \"File too large\" exactly as an induced disk failure does.
///
/// The file size signal is ignored so the failure surfaces as the write error
/// the command reports, instead of terminating the process.
fn run_with_file_size_limit(project: &Path, args: &[&str]) -> Output {
    Command::new("sh")
        .arg("-c")
        .arg("trap \"\" XFSZ; ulimit -f 0; exec \"$0\" \"$@\"")
        .arg(env!("CARGO_BIN_EXE_hodei-boards"))
        .args(args)
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .output()
        .expect("run hodei-boards under a file size limit")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn temporary_files(project: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(project.join("backlog/milestones")).expect("read milestones") {
        let entry = entry.expect("read entry");
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.contains(".tmp") || name.ends_with('~') || name.starts_with(".~") {
            found.push(name);
        }
    }
    found
}

#[test]
fn milestone_file_survives_a_failed_write() {
    let project = unique_project("write-failure");
    let milestone = project.join("backlog/milestones/m-0 - release-uno.md");
    fs::write(&milestone, MILESTONE).expect("write milestone");
    let before = fs::read(&milestone).expect("read milestone");

    // Settle the configuration migration outside the limit so the only write
    // that can fail is the milestone write itself.
    let settled = run(&project, &["milestone", "list", "--plain"]);
    assert!(settled.status.success(), "{}", stderr(&settled));

    let output = run_with_file_size_limit(
        &project,
        &[
            "milestone",
            "rename",
            "Release Uno",
            "Release Uno",
            "--due-date",
            "2026-09-30",
        ],
    );
    assert!(
        !output.status.success(),
        "a failed write must not report success: {}",
        stdout(&output)
    );
    let message = stderr(&output);
    assert!(
        message.contains("File too large"),
        "the failure must be reported: {message}"
    );
    assert!(
        message.contains("release-uno.md"),
        "the failure must name the milestone file: {message}"
    );
    assert_eq!(
        fs::read(&milestone).expect("read milestone"),
        before,
        "the milestone file must keep its original bytes"
    );
    assert!(
        temporary_files(&project).is_empty(),
        "the failed write must not leave a temporary file"
    );
    let _ = fs::remove_dir_all(&project);
}

#[test]
fn milestone_identity_lock_blocks_a_concurrent_rename() {
    let project = unique_project("lock-contention");
    let milestone = project.join("backlog/milestones/m-0 - release-uno.md");
    fs::write(&milestone, MILESTONE).expect("write milestone");
    let before = fs::read(&milestone).expect("read milestone");
    let lock = content_record_lock_path(&project.join("backlog"), "milestone", "m-0");
    fs::create_dir_all(&lock).expect("hold the identity lock");

    let output = run(
        &project,
        &["milestone", "rename", "Release Uno", "Release Dos"],
    );
    assert!(
        !output.status.success(),
        "the held lock must fail the rename"
    );
    assert!(
        stderr(&output).contains("being modified by another process"),
        "unexpected stderr: {}",
        stderr(&output)
    );
    assert_eq!(
        fs::read(&milestone).expect("read milestone"),
        before,
        "the milestone file must stay untouched"
    );
    let _ = fs::remove_dir_all(&project);
}

#[test]
fn milestone_operations_release_their_identity_lock() {
    let project = unique_project("lock-residue");
    let added = run(
        &project,
        &[
            "milestone",
            "add",
            "Release Two",
            "--due-date",
            "2026-09-30",
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let renamed = run(
        &project,
        &["milestone", "rename", "Release Two", "Release Tres"],
    );
    assert!(renamed.status.success(), "{}", stderr(&renamed));
    let removed = run(&project, &["milestone", "remove", "Release Tres"]);
    assert!(removed.status.success(), "{}", stderr(&removed));

    let locks = project.join("backlog/.locks");
    let held: Vec<String> = fs::read_dir(&locks)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("milestone-"))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        held.is_empty(),
        "the milestone identity lock must be released: {held:?}"
    );
    let _ = fs::remove_dir_all(&project);
}
