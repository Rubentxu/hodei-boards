//! Wake feed CLI journey (HDB-369 / R12-WAKE).
//!
//! Drives the real binary over a seeded local project: the
//! `watch --actor --json` NDJSON feed emits typed wakes filtered
//! by local actor scope (assigned or reserved tasks), resumes by
//! cursor without duplicates, reports dependency transitions
//! across invocations from the persisted feed state, follows
//! corpus changes live, and never writes tasks or claims.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::Value;

const FIXTURE: &str = include_str!("../../../compat/fixtures/minimal-project/backlog/config.yml");

fn fixture_root() -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-watch-feed-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or_default()
    ));
    let backlog = root.join("backlog");
    for dir in ["tasks", "drafts", "docs", "decisions", "milestones", "archive/tasks"] {
        std::fs::create_dir_all(backlog.join(dir)).expect("fixture dir");
    }
    std::fs::write(backlog.join("config.yml"), FIXTURE).expect("config");
    root
}

fn task_file(id: &str, title: &str, status: &str, assignee: &str, dependencies: &[&str]) -> String {
    let dependencies = if dependencies.is_empty() {
        "dependencies: []".to_string()
    } else {
        let mut text = "dependencies:".to_string();
        for dependency in dependencies {
            text.push_str(&format!("\n  - {dependency}"));
        }
        text
    };
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee:\n  - {assignee}\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: []\npriority: medium\n{dependencies}\n---\n\n## Description\n\n{title} body.\n"
    )
}

const UNANSWERED_QUESTION: &str = "\n## Questions & answers\n\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-01T00:00:00Z\n\n> Which store?\n<!-- SECTION:QUESTIONS:END -->\n";

fn seed(root: &Path) {
    let backlog = root.join("backlog");
    let write = |relative: &str, content: &str| {
        std::fs::write(backlog.join(relative), content).expect("seed record");
    };
    write(
        "tasks/task-1 - Alpha.md",
        &task_file("TASK-1", "Alpha", "To Do", "alice", &[]),
    );
    let mut beta = task_file("TASK-2", "Beta", "To Do", "alice", &["TASK-1"]);
    while beta.ends_with('\n') {
        beta.pop();
    }
    beta.push_str(UNANSWERED_QUESTION);
    write("tasks/task-2 - Beta.md", &beta);
    let mut gamma = task_file("TASK-3", "Gamma", "To Do", "bob", &[]);
    while gamma.ends_with('\n') {
        gamma.pop();
    }
    gamma.push_str(UNANSWERED_QUESTION);
    write("tasks/task-3 - Gamma.md", &gamma);
}

fn run_watch(root: &Path, args: &[&str]) -> (bool, String, String) {
    let output = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(root)
        .env("BACKLOG_CWD", root)
        .args(["watch"])
        .args(args)
        .output()
        .expect("watch run");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn ndjson(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("NDJSON line is JSON"))
        .collect()
}

fn claim_records(backlog: &Path) -> Vec<PathBuf> {
    let locks = backlog.join(".locks");
    if !locks.exists() {
        return Vec::new();
    }
    fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "json") {
                out.push(path);
            }
        }
    }
    let mut records = Vec::new();
    collect(&locks, &mut records);
    records
}

/// AC1/AC2: one-shot NDJSON is typed and actor-filtered, a
/// repeated fetch from the consumed cursor prints nothing, and
/// replay from cursor 0 re-offers the same sequences (no
/// renumbering after the state persisted). AC4: marking the
/// dependency Done surfaces a dependency-resolved wake for the
/// assignee only. Consuming wakes writes no claims.
#[test]
fn watch_cli_emits_filtered_ndjson_and_resumes_by_cursor() {
    let root = fixture_root();
    seed(&root);
    let (help_ok, help_out, _) = run_watch(&root, &["--help"]);
    assert!(help_ok, "watch --help failed");
    assert!(help_out.contains("--actor"), "{help_out}");
    let (no_actor_ok, _, _) = run_watch(&root, &["--json"]);
    assert!(!no_actor_ok, "watch without --actor must fail");
    let (no_json_ok, _, _) = run_watch(&root, &["--actor", "alice"]);
    assert!(!no_json_ok, "watch without --json must fail");

    let (ok, stdout, stderr) = run_watch(&root, &["--actor", "alice", "--json"]);
    assert!(ok, "first watch failed: {stderr}");
    let events = ndjson(&stdout);
    assert_eq!(events.len(), 1, "{stdout}");
    assert_eq!(events[0]["kind"], "question-pending");
    assert_eq!(events[0]["taskId"], "TASK-2");
    assert_eq!(events[0]["sequence"], 1);
    assert_eq!(events[0]["suggestionDoesNotReserve"], true);
    assert_eq!(events[0]["questionIndex"], 1);
    let task2_before = std::fs::read_to_string(
        root.join("backlog/tasks/task-2 - Beta.md"),
    )
    .expect("task2 file");

    let (ok, stdout, stderr) =
        run_watch(&root, &["--actor", "alice", "--json", "--cursor", "1"]);
    assert!(ok, "cursor watch failed: {stderr}");
    assert_eq!(ndjson(&stdout).len(), 0, "cursor repeat duplicated: {stdout}");

    let (ok, stdout, stderr) =
        run_watch(&root, &["--actor", "bob", "--json", "--cursor", "0"]);
    assert!(ok, "bob watch failed: {stderr}");
    let bob_events = ndjson(&stdout);
    assert_eq!(bob_events.len(), 1, "{stdout}");
    assert_eq!(bob_events[0]["taskId"], "TASK-3");
    assert_eq!(bob_events[0]["sequence"], 2);

    std::fs::write(
        root.join("backlog/tasks/task-1 - Alpha.md"),
        task_file("TASK-1", "Alpha", "Done", "alice", &[]),
    )
    .expect("mark dependency done");
    let (ok, stdout, stderr) =
        run_watch(&root, &["--actor", "alice", "--json", "--cursor", "1"]);
    assert!(ok, "transition watch failed: {stderr}");
    let events = ndjson(&stdout);
    assert_eq!(events.len(), 1, "{stdout}");
    assert_eq!(events[0]["kind"], "dependency-resolved");
    assert_eq!(events[0]["taskId"], "TASK-2");
    assert_eq!(events[0]["sequence"], 3);
    assert_eq!(events[0]["resolvedDependencies"], serde_json::json!(["TASK-1"]));

    let (ok, stdout, stderr) =
        run_watch(&root, &["--actor", "bob", "--json", "--cursor", "0"]);
    assert!(ok, "bob replay failed: {stderr}");
    let bob_events = ndjson(&stdout);
    assert_eq!(bob_events.len(), 1, "bob must not see alice transition: {stdout}");
    assert_eq!(bob_events[0]["taskId"], "TASK-3");

    let task2_after =
        std::fs::read_to_string(root.join("backlog/tasks/task-2 - Beta.md"))
            .expect("task2 file after");
    assert_eq!(task2_before, task2_after, "watch must not rewrite tasks");
    assert!(
        claim_records(&root.join("backlog")).is_empty(),
        "consuming wakes must not reserve tasks"
    );
    let _ = std::fs::remove_dir_all(&root);
}

fn spawn_follow(root: &Path, actor: &str, cursor: u64) -> (Child, mpsc::Receiver<String>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(root)
        .env("BACKLOG_CWD", root)
        .args([
            "watch",
            "--actor",
            actor,
            "--json",
            "--cursor",
            &cursor.to_string(),
            "--follow",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn watch --follow");
    let stdout = child.stdout.take().expect("follow stdout");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            match line {
                Ok(line) => {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    (child, receiver)
}

fn next_ndjson(receiver: &mpsc::Receiver<String>) -> Value {
    let deadline = Duration::from_secs(15);
    loop {
        let line = receiver
            .recv_timeout(deadline)
            .expect("timed out waiting for a wake line");
        if line.trim().is_empty() {
            continue;
        }
        return serde_json::from_str(&line).expect("follow line is JSON");
    }
}

/// AC1 (follow): the stream emits the pending wake at once and
/// a new dependency-resolved wake after the corpus changes,
/// without caller intervention and without a daemon.
#[test]
fn watch_cli_follow_streams_transitions() {
    let root = fixture_root();
    seed(&root);
    let (mut child, receiver) = spawn_follow(&root, "alice", 0);
    let first = next_ndjson(&receiver);
    assert_eq!(first["kind"], "question-pending", "{first}");
    assert_eq!(first["taskId"], "TASK-2", "{first}");

    std::fs::write(
        root.join("backlog/tasks/task-1 - Alpha.md"),
        task_file("TASK-1", "Alpha", "Done", "alice", &[]),
    )
    .expect("mark dependency done");
    let second = next_ndjson(&receiver);
    assert_eq!(second["kind"], "dependency-resolved", "{second}");
    assert_eq!(second["taskId"], "TASK-2", "{second}");

    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&root);
}
