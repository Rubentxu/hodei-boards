//! HDB-53 freshness journeys over the existing
//! `task evidence list` surface: the default derivation stays
//! verbatim (HDB-31/HDB-47: renumbering and body edits keep a
//! verified support accrediting), while the report now exposes
//! the observed current code revision and each support's
//! descriptive freshness, and `--require-freshness` stops
//! accrediting in current whatever recorded provenance moved.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb53-{tag}-{}-{nanos}-{counter}",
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
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Freshness Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn task_path(root: &Path) -> PathBuf {
    root.join("backlog/tasks/task-1 - Freshness Work.md")
}

fn write_task(root: &Path, body: &str, criteria: &[&str]) -> PathBuf {
    let lines: Vec<String> = criteria
        .iter()
        .enumerate()
        .map(|(index, text)| format!("- [ ] #{} {text}", index + 1))
        .collect();
    let content = format!(
        "---\nid: TASK-1\ntitle: Freshness Work\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\n{body}\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n{}\n<!-- AC:END -->\n",
        lines.join("\n")
    );
    let path = task_path(root);
    fs::write(&path, content).expect("write task");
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

fn run_ok(project: &Path, args: &[&str]) -> Value {
    let output = run(project, args);
    assert_eq!(
        output.status.code(),
        Some(0),
        "args {args:?} stdout: {} stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid JSON ({error}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn run_ok_text(project: &Path, args: &[&str]) -> String {
    let output = run(project, args);
    assert_eq!(
        output.status.code(),
        Some(0),
        "args {args:?} stdout: {} stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("text output")
}

fn evidence_list(root: &Path, extra: &[&str]) -> Value {
    let mut args = vec!["task", "evidence", "list", "TASK-1", "--json"];
    args.extend_from_slice(extra);
    run_ok(root, &args)
}

fn support_by_producer<'a>(group: &'a Value, producer: &str) -> &'a Value {
    group["supports"]
        .as_array()
        .expect("supports")
        .iter()
        .find(|support| support["record"]["producer"] == json!(producer))
        .unwrap_or_else(|| panic!("support by {producer} in {group}"))
}

/// Before/after over one verified support: default reuse survives
/// renumbering and a body-only edit (HDB-31/HDB-47 verbatim);
/// freshness is exposed descriptively, and only an explicit
/// `--require-freshness` degrades accreditation for a moved task
/// or code revision.
#[test]
fn freshness_exposure_and_required_freshness_before_after() {
    let root = unique_project("freshness");
    let first = "Freshness criterion one holds";
    let second = "Freshness criterion two renders";
    write_task(&root, "Body version one.", &[first, second]);

    let pass = run_ok(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            "producer-fresh",
            "--method",
            "cmd:true",
            "--run",
            "true",
            "--code-revision",
            "code-a",
            "--json",
        ],
    );
    assert_eq!(pass["codeRevision"], json!("code-a"));
    assert!(pass["taskRevision"].as_str().is_some_and(|r| !r.is_empty()));

    // Untouched: verified and fulfilling, no current code revision
    // observed, no freshness demanded or claimed.
    let report = evidence_list(&root, &[]);
    let group = &report["criteria"][0];
    assert_eq!(group["fulfilledByVerifiedSupport"], json!(true));
    let support = support_by_producer(group, "producer-fresh");
    assert_eq!(support["derivedState"], json!("verified"));
    assert!(report.get("currentCodeRevision").is_none(), "{report}");
    assert!(report.get("requiredFreshness").is_none(), "{report}");
    assert!(support.get("freshness").is_none(), "{support}");

    // Renumbering (insert before): HDB-31 reuse verbatim. The file
    // bytes moved, so descriptive freshness notes the task
    // dimension without degrading the state.
    write_task(
        &root,
        "Body version one.",
        &["Inserted criterion zero", first, second],
    );
    let report = evidence_list(&root, &[]);
    assert_ne!(
        report["taskRevision"].as_str(),
        pass["taskRevision"].as_str()
    );
    let group = &report["criteria"][1];
    assert_eq!(group["currentIndex"], json!(2));
    assert_eq!(group["fulfilledByVerifiedSupport"], json!(true));
    let support = support_by_producer(group, "producer-fresh");
    assert_eq!(support["record"]["id"], pass["id"]);
    assert_eq!(support["derivedState"], json!("verified"));
    assert_eq!(support["freshness"], json!("stale-task-revision"));

    // Body-only edit (criteria untouched): before, the default
    // report still accredits verbatim (HDB-47).
    write_task(
        &root,
        "Body version two.",
        &["Inserted criterion zero", first, second],
    );
    let report = evidence_list(&root, &[]);
    let group = &report["criteria"][1];
    assert_eq!(group["fulfilledByVerifiedSupport"], json!(true));
    assert_eq!(
        support_by_producer(group, "producer-fresh")["derivedState"],
        json!("verified")
    );
    // After: demanding freshness against the current task revision
    // stops accrediting in current; the record stays verbatim.
    let demanded = evidence_list(&root, &["--require-freshness"]);
    assert_eq!(
        demanded["requiredFreshness"]["taskRevision"],
        demanded["taskRevision"]
    );
    let group = &demanded["criteria"][1];
    assert_eq!(group["fulfilledByVerifiedSupport"], json!(false));
    let support = support_by_producer(group, "producer-fresh");
    assert_eq!(support["derivedState"], json!("stale-revision"));
    assert_eq!(support["freshness"], json!("stale-task-revision"));
    assert_eq!(support["record"]["id"], pass["id"]);
    assert_eq!(support["record"]["codeRevision"], json!("code-a"));
    // The plain report shows the same distinction to the reader.
    let plain = run_ok_text(
        &root,
        &["task", "evidence", "list", "TASK-1", "--require-freshness"],
    );
    assert!(plain.contains("state=stale-revision"), "{plain}");
    assert!(plain.contains("freshness=stale-task-revision"), "{plain}");
    assert!(plain.contains("code-revision=code-a"), "{plain}");
    let _ = fs::remove_dir_all(&root);
}

/// Code dimension: a support recorded against `code-a` accredits
/// by default even when the observed current code revision moved;
/// the move is exposed (`currentCodeRevision` plus per-support
/// freshness) and, only when freshness is required, the support
/// derives `stale-revision` and accredits nothing in current.
#[test]
fn code_change_is_exposed_and_degrades_only_when_freshness_is_required() {
    let root = unique_project("code-freshness");
    let path = write_task(
        &root,
        "Body version one.",
        &["Code freshness criterion holds"],
    );
    run_ok(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            "producer-code",
            "--method",
            "cmd:true",
            "--run",
            "true",
            "--code-revision",
            "code-a",
            "--json",
        ],
    );
    let before = fs::read(&path).expect("task bytes");

    // Fresh under the same current code revision.
    let fresh = evidence_list(
        &root,
        &["--current-code-revision", "code-a", "--require-freshness"],
    );
    assert_eq!(fresh["currentCodeRevision"], json!("code-a"));
    assert_eq!(fresh["requiredFreshness"]["codeRevision"], json!("code-a"));
    let group = &fresh["criteria"][0];
    assert_eq!(group["fulfilledByVerifiedSupport"], json!(true));
    let support = support_by_producer(group, "producer-code");
    assert_eq!(support["derivedState"], json!("verified"));
    assert_eq!(support["freshness"], json!("current"));

    // Code moved, freshness not required: exposed, not degraded.
    let exposed = evidence_list(&root, &["--current-code-revision", "code-b"]);
    assert_eq!(exposed["currentCodeRevision"], json!("code-b"));
    assert!(exposed.get("requiredFreshness").is_none(), "{exposed}");
    let group = &exposed["criteria"][0];
    assert_eq!(group["fulfilledByVerifiedSupport"], json!(true));
    let support = support_by_producer(group, "producer-code");
    assert_eq!(support["derivedState"], json!("verified"));
    assert_eq!(support["freshness"], json!("stale-code-revision"));

    // Code moved and freshness required: no longer accredits.
    let degraded = evidence_list(
        &root,
        &["--current-code-revision", "code-b", "--require-freshness"],
    );
    assert_eq!(degraded["currentCodeRevision"], json!("code-b"));
    let group = &degraded["criteria"][0];
    assert_eq!(group["fulfilledByVerifiedSupport"], json!(false));
    let support = support_by_producer(group, "producer-code");
    assert_eq!(support["derivedState"], json!("stale-revision"));
    assert_eq!(support["freshness"], json!("stale-code-revision"));
    assert_eq!(support["record"]["codeRevision"], json!("code-a"));

    // Default list is untouched by all of the above, and reads
    // never write the task file.
    let plain = run_ok_text(
        &root,
        &[
            "task",
            "evidence",
            "list",
            "TASK-1",
            "--current-code-revision",
            "code-b",
            "--require-freshness",
        ],
    );
    assert!(plain.contains("code-revision code-b"), "{plain}");
    assert!(plain.contains("state=stale-revision"), "{plain}");
    assert!(plain.contains("not-fulfilled"), "{plain}");
    let report = evidence_list(&root, &[]);
    assert_eq!(report["taskStatus"], json!("To Do"));
    assert_eq!(
        support_by_producer(&report["criteria"][0], "producer-code")["derivedState"],
        json!("verified")
    );
    assert_eq!(fs::read(&path).expect("task bytes at end"), before);
    let _ = fs::remove_dir_all(&root);
}
