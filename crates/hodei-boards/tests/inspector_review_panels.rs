//! Integration tests for HDB-236 (UXLAB-I):
//! - AC1: lazy inspector panels never read evidence for closed cards;
//!        opening loads dossier/criteria/claim/evidence bound to real
//!        task revision; stale revisions block confirmation.
//! - AC2: continue an agent proposal through change.preview ->
//!        change.view -> change.apply, verify receipt and Markdown via
//!        CLI, and verify redo rebuilds on current revision without
//!        undoing previously applied changes.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use hodei_boards::task_changes::{
    apply_change, local_binding, preview_changes, redo_change, view_change, ChangeEdit,
    PreloadedClaims, PreviewItemRequest,
};
use hodei_boards::work_experience::{
    check_review_revision_guard, inspector_review_local, panels_with_options_local,
    PanelLoadOptions,
};
use hodei_boards_backlog::claims::task_revision;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task;
use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_hodei-boards")
}

fn unique_project(label: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb236-{label}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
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
        "\"project_name\": \"InspectorTest\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, title: &str, criteria: &[(&str, bool)]) {
    let path = root.join("backlog/tasks").join(format!("{id} - task.md"));
    fs::create_dir_all(path.parent().expect("tasks parent")).expect("mkdir tasks");
    let mut body = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\n---\n\n## Description\nTest task.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n"
    );
    for (idx, (text, checked)) in criteria.iter().enumerate() {
        let mark = if *checked { "x" } else { " " };
        body.push_str(&format!("- [{mark}] #{} {text}\n", idx + 1));
    }
    body.push_str("<!-- AC:END -->\n");
    fs::write(path, body).expect("write task");
}

fn run_json(root: &Path, args: &[&str]) -> Value {
    let output = Command::new(bin())
        .current_dir(root)
        .args(args)
        .output()
        .expect("run cli");
    assert!(
        output.status.success(),
        "cli {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("parse json")
}

#[test]
fn deferred_inspector_skips_evidence_store_and_keeps_real_revision() {
    let root = unique_project("lazy");
    write_task(
        &root,
        "TASK-1",
        "Alpha",
        &[("Tokens refresh", true), ("Sessions expire", false)],
    );
    // Corrupt evidence store file so any read attempt would surface as `unknown` / error.
    let evidence_dir = root.join("backlog/.evidence");
    fs::create_dir_all(&evidence_dir).expect("mkdir evidence");
    fs::write(evidence_dir.join("TASK-1.json"), "{not-valid-json").expect("write corrupt evidence");

    let project = ProjectContext::open(&root).expect("open project");
    let all = task::load_all_tasks(&project).expect("load tasks");
    let expected_rev = task_revision(&all[0]);

    // Closed card: deferred options must NOT query evidence store.
    let deferred_panels =
        panels_with_options_local(&project, "TASK-1", Some("alice"), PanelLoadOptions::deferred())
            .expect("deferred panels");
    assert_eq!(deferred_panels.evidence.meta.status, "deferred");
    assert_eq!(
        deferred_panels.evidence.meta.revision.as_deref(),
        expected_rev.as_deref()
    );
    assert!(
        deferred_panels
            .evidence
            .meta
            .coverage
            .contains("not queried"),
        "expected deferred coverage message, got {}",
        deferred_panels.evidence.meta.coverage
    );

    let deferred_snapshot =
        inspector_review_local(&project, "TASK-1", Some("alice"), PanelLoadOptions::deferred())
            .expect("deferred snapshot");
    assert!(!deferred_snapshot.evidence_loaded);
    assert_eq!(deferred_snapshot.evidence_status, "deferred");
    assert!(!deferred_snapshot.dossier_loaded);
    assert_eq!(deferred_snapshot.dossier_status, "deferred");
    assert_eq!(deferred_snapshot.task_revision, expected_rev);
    assert_eq!(deferred_snapshot.criteria_done, 1);
    assert_eq!(deferred_snapshot.criteria_total, 2);
    assert!(deferred_snapshot
        .deferred_sections
        .contains(&"evidence".to_string()));
    assert!(deferred_snapshot
        .deferred_sections
        .contains(&"dossier".to_string()));

    // Opened card: loading evidence now actually reads the store (surfaces corrupt store as unknown).
    let open_snapshot =
        inspector_review_local(&project, "TASK-1", Some("alice"), PanelLoadOptions::all())
            .expect("open snapshot");
    assert!(open_snapshot.evidence_loaded);
    assert!(open_snapshot.dossier_loaded);
    assert_eq!(open_snapshot.task_revision, expected_rev);
    assert_eq!(open_snapshot.evidence_status, "unknown");
    assert!(open_snapshot.deferred_sections.is_empty());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn revision_guard_blocks_stale_or_missing_revisions() {
    let rev_a = "a".repeat(64);
    let rev_b = "b".repeat(64);
    assert!(check_review_revision_guard(&rev_a, &rev_a).is_ok());
    assert!(check_review_revision_guard(&rev_a, &rev_b)
        .unwrap_err()
        .contains("TASK_CHANGED"));
    assert!(check_review_revision_guard("", &rev_a)
        .unwrap_err()
        .contains("TASK_REVISION_UNKNOWN"));
    assert!(check_review_revision_guard(&rev_a, "  ")
        .unwrap_err()
        .contains("TASK_REVISION_UNKNOWN"));
}

#[test]
fn continue_agent_proposal_verifies_receipt_markdown_and_redo_does_not_undo() {
    let root = unique_project("proposal-flow");
    write_task(
        &root,
        "TASK-1",
        "Alpha",
        &[("Criterion one", false)],
    );
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = PreloadedClaims::new();
    let now = 1_700_000_000;

    let edit = ChangeEdit {
        title: Some("Alpha updated".to_string()),
        ..ChangeEdit::default()
    };
    let preview = preview_changes(
        &project,
        &binding,
        &[PreviewItemRequest {
            task_id: "TASK-1".to_string(),
            edit,
        }],
        &claims,
        now,
        None,
    )
    .expect("preview changes");
    let token = preview["token"].as_str().expect("preview token").to_string();

    // Inspector revision matches change.preview expectedRevision and change.view currentRevision.
    let snapshot =
        inspector_review_local(&project, "TASK-1", Some("alice"), PanelLoadOptions::deferred())
            .expect("inspector snapshot");
    let viewed = view_change(&project, &token, &binding, &claims, now + 1, None).expect("view");
    let item = &viewed["items"][0];
    assert_eq!(
        item["expectedRevision"].as_str(),
        snapshot.task_revision.as_deref()
    );
    assert_eq!(
        item["currentRevision"].as_str(),
        snapshot.task_revision.as_deref()
    );

    // Apply proposal and verify confirmed receipt.
    let applied = apply_change(&project, &token, &binding, None, &claims, now + 2, None)
        .expect("apply change");
    let receipt_item = &applied["receipt"]["items"][0];
    assert_eq!(receipt_item["state"], "confirmed");
    let receipt_id = receipt_item["receiptId"].as_str().expect("receipt id");
    assert!(receipt_id.starts_with("rcpt-"));
    let resulting_rev = receipt_item["resultingRevision"]
        .as_str()
        .expect("resultingRevision");
    assert_eq!(resulting_rev.len(), 64);

    // Verify Markdown task file via CLI matches applied proposal.
    let cli_task = run_json(&root, &["task", "view", "TASK-1", "--json"]);
    let cli_title = cli_task
        .get("title")
        .or_else(|| cli_task.get("task").and_then(|t| t.get("title")))
        .and_then(Value::as_str);
    assert_eq!(cli_title, Some("Alpha updated"), "cli_task={cli_task}");
    let md_path = fs::read_dir(root.join("backlog/tasks"))
        .expect("read tasks dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    let lower = name.to_ascii_lowercase();
                    lower.starts_with("task-1 - ") && lower.ends_with(".md")
                })
        })
        .expect("find TASK-1 markdown file");
    let md_after_apply = fs::read_to_string(&md_path).expect("read markdown");
    assert!(md_after_apply.contains("title: Alpha updated"));

    // Calling redo rebuilds a new token against the CURRENT revision — it must NOT undo Markdown.
    let redone = redo_change(&project, &token, &binding, &claims, now + 3, None).expect("redo");
    let new_token = redone["token"].as_str().expect("new redo token");
    assert_ne!(new_token, token);
    assert_eq!(redone["replacesToken"].as_str(), Some(token.as_str()));
    assert_eq!(
        redone["items"][0]["expectedRevision"].as_str(),
        Some(resulting_rev)
    );
    let md_after_redo = fs::read_to_string(&md_path).expect("read markdown after redo");
    assert_eq!(
        md_after_redo, md_after_apply,
        "redo must never undo previously applied Markdown"
    );

    let _ = fs::remove_dir_all(&root);
}
