//! HDB-41 (UX-03) integration: two projects reusing the same
//! visible task id keep distinct tasks under the complete global
//! key, portable links cross only to their authorized owner
//! (uniform not-found otherwise), a shared descendant reached by
//! several paths/projects is counted once, unknown dependencies
//! are never unblocked, a down or stale source degrades to
//! partial coverage with its served revision while the rest
//! stays useful, rebuilding the derived index writes no task
//! byte, editing through the portfolio goes through the owning
//! source service and returns its receipt/revision, and the API
//! and CLI return the same authorized view for one principal.
//!
//! Split by responsibility (HDB-224): the shared fixtures
//! stay in this root module; `visibility` holds the
//! authorized-visibility and blocking-graph cases,
//! `cli` the CLI-presented degraded coverage, rebuild
//! and edit cases, and `api` the HTTP/API parity case.
//! One Cargo target.

use std::collections::BTreeMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::interfaces::local_api::{router, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::{WorkFilter, DEFAULT_MAX_SOURCE_AGE_SECS};
use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb41-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    root
}

fn write_project(root: &Path, name: &str) {
    fs::write(
        root.join("backlog/config.yml"),
        format!(
            "project_name: \"{name}\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/bin/true\"\nauto_open_browser: false\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: false\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"TASK\"\n"
        ),
    )
    .expect("write config");
}

fn write_task(
    root: &Path,
    file: &str,
    id: &str,
    title: &str,
    status: &str,
    deps: &[&str],
    parent: Option<&str>,
    identity: Option<(&str, &str, &str)>,
) {
    let deps_block = if deps.is_empty() {
        "dependencies: []\n".to_string()
    } else {
        let lines: Vec<String> = deps.iter().map(|dep| format!("  - {dep}")).collect();
        format!("dependencies:\n{}\n", lines.join("\n"))
    };
    let parent_block = parent
        .map(|value| format!("parent_task_id: {value}\n"))
        .unwrap_or_default();
    let identity_block = identity
        .map(|(account, source, incarnation)| {
            format!(
                "hodei:\n  schemaVersion: 1\n  identity:\n    account: '{account}'\n    sourceId: '{source}'\n    taskId: '{id}'\n    incarnation: '{incarnation}'\n"
            )
        })
        .unwrap_or_default();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n{deps_block}{parent_block}{identity_block}---\n\n## Description\n\nBody of {id}.\n"
    );
    fs::write(root.join("backlog/tasks").join(file), content).expect("write task");
}

/// Alpha (identity account acme / src-a) and Beta (acme / src-b)
/// with the same TASK-1 id, a shared Beta descendant TASK-5
/// blocking two Alpha tasks, one unknown dependency and one
/// native parent that must never count as a blocker.
fn two_projects(tag: &str) -> (PathBuf, PathBuf) {
    let alpha = unique_project(&format!("{tag}-alpha"));
    let beta = unique_project(&format!("{tag}-beta"));
    write_project(&alpha, "Alpha");
    write_project(&beta, "Beta");
    write_task(
        &alpha,
        "task-1 - Alpha one.md",
        "TASK-1",
        "Alpha one",
        "To Do",
        &[],
        None,
        Some(("acme", "src-a", "a1")),
    );
    write_task(
        &alpha,
        "task-2 - Alpha two.md",
        "TASK-2",
        "Alpha two",
        "To Do",
        &["boards://acme/src-b/TASK-5@s1"],
        None,
        None,
    );
    write_task(
        &alpha,
        "task-3 - Alpha three.md",
        "TASK-3",
        "Alpha three",
        "To Do",
        &["TASK-1", "boards://acme/src-b/TASK-5@s1"],
        None,
        None,
    );
    write_task(
        &alpha,
        "task-4 - Alpha four.md",
        "TASK-4",
        "Alpha four",
        "To Do",
        &["TASK-99"],
        None,
        None,
    );
    write_task(
        &alpha,
        "task-6 - Alpha six.md",
        "TASK-6",
        "Alpha six",
        "To Do",
        &["TASK-1"],
        None,
        None,
    );
    write_task(
        &alpha,
        "task-8 - Alpha eight.md",
        "TASK-8",
        "Alpha eight",
        "To Do",
        &[],
        Some("TASK-1"),
        None,
    );
    write_task(
        &beta,
        "task-1 - Beta one.md",
        "TASK-1",
        "Beta one",
        "To Do",
        &[],
        None,
        Some(("acme", "src-b", "b1")),
    );
    write_task(
        &beta,
        "task-5 - Shared.md",
        "TASK-5",
        "Shared",
        "To Do",
        &[],
        None,
        Some(("acme", "src-b", "s1")),
    );
    write_task(
        &beta,
        "task-7 - Beta seven.md",
        "TASK-7",
        "Beta seven",
        "Done",
        &[],
        None,
        None,
    );
    (alpha, beta)
}

fn run(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("TMPDIR", std::env::temp_dir())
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

fn run_json(project: &Path, args: &[&str]) -> Value {
    let output = run(project, args);
    assert!(output.status.success(), "{} {:?}", stderr(&output), args);
    serde_json::from_str(&stdout(&output))
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", stdout(&output)))
}

fn list_sources(_project: &Path, alpha: &Path, beta: &Path) -> Vec<String> {
    vec![
        "--source".to_string(),
        alpha.to_string_lossy().into_owned(),
        "--source".to_string(),
        beta.to_string_lossy().into_owned(),
    ]
}

fn snapshot(roots: &[&Path]) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    for root in roots {
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).expect("read dir") {
                let entry = entry.expect("dir entry");
                let path = entry.path();
                let relative = path
                    .strip_prefix(root)
                    .expect("relative")
                    .to_string_lossy()
                    .into_owned();
                if relative.starts_with(".git") || relative.contains("/.git") {
                    continue;
                }
                if path.is_dir() {
                    stack.push(path);
                } else {
                    let key = format!("{}:{relative}", root.file_name().unwrap().to_string_lossy());
                    out.insert(key, fs::read(&path).expect("read bytes"));
                }
            }
        }
    }
    out
}

fn entry<'a>(view: &'a Value, canonical: &str) -> &'a Value {
    view["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["canonicalKey"] == canonical)
        .unwrap_or_else(|| panic!("entry {canonical} missing in {view}"))
}

fn run_git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn entries_by_task_id<'a>(view: &'a Value, task_id: &str) -> Vec<&'a Value> {
    view["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .filter(|entry| entry["taskId"] == task_id)
        .collect()
}

#[path = "portfolio_work/api.rs"]
mod api;
#[path = "portfolio_work/cli.rs"]
mod cli;
#[path = "portfolio_work/visibility.rs"]
mod visibility;
