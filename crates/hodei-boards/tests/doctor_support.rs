//! Integration tests for the redacted support bundle (HDB-302).
//!
//! `hodei-boards doctor --support` prints versions, platform, project
//! paths, counts and channel health for an issue report. It must never
//! leak task titles or bodies, corpus file names, or secret values, even
//! when the corpus itself contains credential-looking lines. The plain
//! corpus doctor keeps its review output, but credential values inside
//! reference lines are redacted there too.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Support Fixture\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/msedit'\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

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
        let project = Self { path };
        project.write("backlog/config.yml", CONFIG);
        for directory in [
            "backlog/tasks",
            "backlog/docs",
            "backlog/decisions",
            "backlog/drafts",
            "backlog/archive/tasks",
        ] {
            fs::create_dir_all(project.path.join(directory)).expect("create project directory");
        }
        project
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
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_in(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .args(args)
        .current_dir(root)
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE")
        .env_remove("HODEI_BOARDS_WORKSPACE_FILE")
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf8 stderr")
}

fn task_markdown(id: &str, title: &str, body: &str) -> String {
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\ncreated_date: '2026-01-01T00:00:00Z'\ndependencies: []\n---\n\n## Description\n\n{body}\n"
    )
}

#[test]
fn support_bundle_redacts_secrets_and_task_content() {
    let project = TempProject::new("support-redaction");
    let body = "Authorization: Bearer SUPPORT-TOKEN-MARKER\n\
                token=SUPPORT-ASSIGN-MARKER password: SUPPORT-PASS-MARKER\n\
                https://user:SUPPORT-URLPASS-MARKER@example.invalid/hook\n\
                -----BEGIN PRIVATE KEY-----\nSUPPORT-PEM-MARKER\n-----END PRIVATE KEY-----\n\
                Ordinary task prose that must stay inside the task file.";
    project.write(
        "backlog/tasks/task-1 - SUPPORT-TITLE-MARKER.md",
        &task_markdown("task-1", "SUPPORT-TITLE-MARKER", body),
    );

    let output = run_in(project.path(), &["doctor", "--support"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "support bundle succeeds on a healthy project: {}",
        stderr(&output)
    );
    let text = stdout(&output);
    for expected in [
        "support bundle (redacted",
        "version: hodei-boards ",
        "platform: os=",
        "counts.tasks: 1",
        "corpus.healthy: true",
        "channels.external_releases: pending",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    for marker in [
        "SUPPORT-TOKEN-MARKER",
        "SUPPORT-ASSIGN-MARKER",
        "SUPPORT-PASS-MARKER",
        "SUPPORT-URLPASS-MARKER",
        "SUPPORT-PEM-MARKER",
        "SUPPORT-TITLE-MARKER",
        "Ordinary task prose",
        "task-1 - SUPPORT",
    ] {
        assert!(
            !text.contains(marker) && !stderr(&output).contains(marker),
            "support output leaked {marker:?}:\n{text}"
        );
    }
}

#[test]
fn support_bundle_without_project_exits_1_without_leaking() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
    let empty = std::env::temp_dir().join(format!("hodei-boards-no-project-{nanos}-{unique}"));
    fs::create_dir_all(&empty).expect("create temp dir");

    let output = run_in(&empty, &["doctor", "--support"]);
    assert_eq!(output.status.code(), Some(1), "no project resolves");
    let text = stdout(&output);
    assert!(text.contains("support bundle (redacted"), "{text}");
    assert!(text.contains("project: unavailable"), "{text}");
    assert!(text.contains("channels.npm: pending"), "{text}");

    let _ = fs::remove_dir_all(&empty);
}

#[test]
fn doctor_preview_redacts_secrets_in_reference_lines() {
    let project = TempProject::new("doctor-reference-redaction");
    project.write(
        "backlog/tasks/task-1 - First.md",
        &task_markdown("task-1", "First", "First body."),
    );
    project.write(
        "backlog/tasks/task-1 - Second.md",
        &task_markdown("task-1", "Second", "Second body."),
    );
    project.write(
        "backlog/tasks/task-3 - Reviewer.md",
        &task_markdown(
            "task-3",
            "Reviewer",
            "See task-1 for details. Authorization: Bearer SUPPORT-DOCTOR-TOKEN",
        ),
    );

    let output = run_in(project.path(), &["doctor"]);
    assert_eq!(output.status.code(), Some(1), "doctor fails on duplicates");
    let text = stdout(&output);
    assert!(
        !text.contains("SUPPORT-DOCTOR-TOKEN"),
        "doctor leaked a bearer token:\n{text}"
    );
    assert!(text.contains("<redacted>"), "redaction marker missing:\n{text}");
    assert!(
        text.contains("See task-1"),
        "ordinary reference text must survive:\n{text}"
    );
}

#[test]
fn support_rejects_combination_with_fix() {
    let project = TempProject::new("support-conflict");
    let output = run_in(project.path(), &["doctor", "--support", "--fix", "--yes"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("cannot be combined"),
        "{}",
        stderr(&output)
    );
    assert!(stdout(&output).is_empty(), "nothing is printed on refusal");
}
