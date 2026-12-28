//! Draft lifecycle: the draft cycle preserves metadata and
//! sections across edit, promotion, demotion and
//! re-promotion reusing released IDs, promotion does not
//! rewrite incoming references to the draft ID, a demote
//! partial-cleanup failure reports the created draft, and
//! the CLI error and JSON surfaces cover the draft
//! lifecycle. The shared fixtures live in the parent module.

use super::*;

const DRAFT_WITH_METADATA: &str = r#"---
id: DRAFT-1
title: Legacy Name
status: Draft
assignee: []
created_date: '2026-01-01T00:00:00Z'
labels: [alpha]
dependencies: []
approval:
  origin:
    app: example-capture
  state: awaiting
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Draft body.
<!-- SECTION:DESCRIPTION:END -->

## Extra Notes

Keep this section.
"#;

#[test]
fn draft_cycle_preserves_metadata_sections_and_reuses_released_ids() {
    let project = unique_project("draft-cycle", true);
    write_file(
        &project,
        "backlog/drafts/draft-1 - Legacy Name.md",
        DRAFT_WITH_METADATA,
    );

    let edit = run(
        &project,
        &[
            "draft",
            "edit",
            "1",
            "--description",
            "Edited body",
            "--priority",
            "high",
            "--assignee",
            "@carol",
            "--add-label",
            "delta",
            "--remove-label",
            "alpha",
        ],
    );
    assert!(edit.status.success(), "stderr: {}", stderr(&edit));
    assert!(stdout(&edit).contains("Updated draft DRAFT-1"));
    // A draft save always names the file after its ID and sanitized title.
    assert!(project
        .join("backlog/drafts/draft-1 - Legacy-Name.md")
        .is_file());
    assert!(!project
        .join("backlog/drafts/draft-1 - Legacy Name.md")
        .exists());
    let edited = read(&project, "backlog/drafts/draft-1 - Legacy-Name.md");
    for expected in [
        "id: DRAFT-1",
        "title: Legacy Name",
        "status: Draft",
        "approval:\n  origin:\n    app: example-capture\n  state: awaiting",
        "## Extra Notes",
        "Keep this section.",
        "<!-- SECTION:DESCRIPTION:BEGIN -->",
        "Edited body",
        "<!-- SECTION:DESCRIPTION:END -->",
        "priority: high",
        "assignee:\n  - '@carol'",
    ] {
        assert!(
            edited.contains(expected),
            "missing {expected:?} in:\n{edited}"
        );
    }
    assert!(edited.contains("  - delta"), "labels: {edited}");
    assert!(!edited.contains("alpha"), "removed label kept: {edited}");

    let promote = run(&project, &["draft", "promote", "1"]);
    assert!(promote.status.success(), "stderr: {}", stderr(&promote));
    assert!(stdout(&promote).contains("Promoted draft DRAFT-1"));
    assert!(!project
        .join("backlog/drafts/draft-1 - Legacy-Name.md")
        .exists());
    assert!(project
        .join("backlog/tasks/task-1 - Legacy-Name.md")
        .is_file());
    let promoted = read(&project, "backlog/tasks/task-1 - Legacy-Name.md");
    for expected in [
        "id: TASK-1",
        "title: Legacy Name",
        "status: To Do",
        "approval:\n  origin:\n    app: example-capture\n  state: awaiting",
        "## Extra Notes",
        "Keep this section.",
        "priority: high",
    ] {
        assert!(
            promoted.contains(expected),
            "missing {expected:?} in:\n{promoted}"
        );
    }

    let progress = run(
        &project,
        &[
            "task",
            "edit",
            "1",
            "--status",
            "In Progress",
            "--ref",
            "TASK-1",
            "--ref",
            "https://example.invalid/keep",
        ],
    );
    assert!(progress.status.success(), "stderr: {}", stderr(&progress));
    let progressed = read(&project, "backlog/tasks/task-1 - Legacy-Name.md");
    assert!(progressed.contains("status: In Progress"));
    assert!(progressed.contains("references:\n  - TASK-1\n  - https://example.invalid/keep"));

    let demote = run(&project, &["task", "demote", "1"]);
    assert!(demote.status.success(), "stderr: {}", stderr(&demote));
    assert!(stdout(&demote).contains("Demoted task TASK-1"));
    assert!(!project
        .join("backlog/tasks/task-1 - Legacy-Name.md")
        .exists());
    // Demoting keeps the record's status and metadata, releases DRAFT-1 again
    // and removes the vacated TASK-1 from its own references.
    let demoted_path = project.join("backlog/drafts/draft-1 - Legacy-Name.md");
    assert!(demoted_path.is_file());
    let demoted = read(&project, "backlog/drafts/draft-1 - Legacy-Name.md");
    assert!(demoted.contains("id: DRAFT-1"), "{demoted}");
    assert!(demoted.contains("status: In Progress"), "{demoted}");
    assert!(demoted.contains("approval:"), "{demoted}");
    assert!(demoted.contains("## Extra Notes"), "{demoted}");
    assert!(
        demoted.contains("references:\n  - https://example.invalid/keep"),
        "own vacated reference not cleaned:\n{demoted}"
    );
    assert!(!demoted.contains("  - TASK-1\n"), "{demoted}");

    // Promoting again reuses the released TASK-1 rather than allocating TASK-2.
    let repromote = run(&project, &["draft", "promote", "1"]);
    assert!(repromote.status.success(), "stderr: {}", stderr(&repromote));
    assert!(project
        .join("backlog/tasks/task-1 - Legacy-Name.md")
        .is_file());
    let repromoted = read(&project, "backlog/tasks/task-1 - Legacy-Name.md");
    assert!(repromoted.contains("id: TASK-1"), "{repromoted}");
    assert!(repromoted.contains("status: In Progress"), "{repromoted}");
    assert!(repromoted.contains("## Extra Notes"), "{repromoted}");

    // Archive keeps draft bytes untouched in archive/drafts.
    let create = run(
        &project,
        &["draft", "create", "-d", "To archive", "Archive Me"],
    );
    assert!(create.status.success(), "stderr: {}", stderr(&create));
    assert!(stdout(&create).contains("Created draft DRAFT-1"));
    let before = read(&project, "backlog/drafts/draft-1 - Archive-Me.md");
    let archive = run(&project, &["draft", "archive", "1"]);
    assert!(archive.status.success(), "stderr: {}", stderr(&archive));
    assert!(stdout(&archive).contains("Archived draft DRAFT-1"));
    assert!(!project
        .join("backlog/drafts/draft-1 - Archive-Me.md")
        .exists());
    assert_eq!(
        read(&project, "backlog/archive/drafts/draft-1 - Archive-Me.md"),
        before
    );
}

#[cfg(unix)]
#[test]
fn demote_partial_cleanup_failure_reports_the_created_draft() {
    let project = unique_project("partial-demote", true);
    write_file(
        &project,
        "backlog/tasks/task-1 - Target.md",
        "---\nid: TASK-1\ntitle: Target\nstatus: In Progress\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nreferences: [TASK-1, https://example.invalid/keep]\n---\n\n## Description\n\nTarget.\n",
    );
    write_file(
        &project,
        "backlog/archive/tasks/task-3 - Archived Dependent.md",
        "---\nid: TASK-3\ntitle: Archived Dependent\nstatus: Done\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-1]\n---\n\n## Description\n\nArchived dependent.\n",
    );
    let archive_dir = project.join("backlog/archive/tasks");
    set_dir_mode(&archive_dir, 0o555);
    if probe_writable(&archive_dir) {
        set_dir_mode(&archive_dir, 0o755);
        return;
    }
    let failed = run(&project, &["task", "demote", "1"]);
    set_dir_mode(&archive_dir, 0o755);
    assert!(
        !failed.status.success(),
        "demote must not report false success"
    );
    let error = stderr(&failed);
    assert!(
        error.contains("Task TASK-1 was demoted to DRAFT-1, but cleaning references failed"),
        "{error}"
    );
    // The only copy now lives in drafts, keeps its metadata and is not lost.
    assert!(!project.join("backlog/tasks/task-1 - Target.md").exists());
    let draft_path = project.join("backlog/drafts/draft-1 - Target.md");
    assert!(draft_path.is_file());
    let draft = read(&project, "backlog/drafts/draft-1 - Target.md");
    assert!(draft.contains("id: DRAFT-1"), "{draft}");
    assert!(draft.contains("status: In Progress"), "{draft}");
    assert!(
        draft.contains("references:\n  - https://example.invalid/keep"),
        "{draft}"
    );
    let archived = read(
        &project,
        "backlog/archive/tasks/task-3 - Archived Dependent.md",
    );
    assert!(archived.contains("TASK-1"), "{archived}");
}

#[test]
fn promote_does_not_rewrite_incoming_references_to_the_draft_id() {
    let project = unique_project("promote-incoming-refs", true);
    write_file(
        &project,
        "backlog/drafts/draft-1 - Draft One.md",
        "---\nid: DRAFT-1\ntitle: Draft One\nstatus: Draft\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nDraft one.\n",
    );
    write_file(
        &project,
        "backlog/tasks/task-5 - Dependent.md",
        "---\nid: TASK-5\ntitle: Dependent\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [DRAFT-1]\n---\n\n## Description\n\nDependent on the draft.\n",
    );
    let before = read(&project, "backlog/tasks/task-5 - Dependent.md");
    let promote = run(&project, &["draft", "promote", "1"]);
    assert!(promote.status.success(), "stderr: {}", stderr(&promote));
    assert!(stdout(&promote).contains("Promoted draft DRAFT-1"));
    assert!(!project
        .join("backlog/drafts/draft-1 - Draft One.md")
        .exists());
    // The oracle promotes the draft itself and leaves incoming references to
    // the old draft ID untouched.
    assert_eq!(
        read(&project, "backlog/tasks/task-5 - Dependent.md"),
        before
    );
    assert!(before.contains("dependencies: [DRAFT-1]"), "{before}");
}

#[test]
fn cli_errors_and_json_surfaces_cover_the_lifecycle() {
    let project = unique_project("cli-errors", true);
    write_file(
        &project,
        "backlog/drafts/draft-1 - Draft One.md",
        "---\nid: DRAFT-1\ntitle: Draft One\nstatus: Draft\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nDraft one.\n",
    );

    let list_json = run(&project, &["draft", "list", "--json", "--sort", "id"]);
    assert!(list_json.status.success(), "stderr: {}", stderr(&list_json));
    let document: serde_json::Value =
        serde_json::from_str(&stdout(&list_json)).expect("draft list JSON");
    assert_eq!(document["schemaVersion"], 1);
    assert_eq!(document["kind"], "draft-list");
    assert_eq!(document["drafts"][0]["id"], "DRAFT-1");
    let create_draft_flag = run(&project, &["task", "create", "--draft", "Flag Draft"]);
    assert!(
        create_draft_flag.status.success(),
        "stderr: {}",
        stderr(&create_draft_flag)
    );
    assert!(stdout(&create_draft_flag).contains("Created draft DRAFT-2"));
    let limited = run(
        &project,
        &[
            "draft",
            "list",
            "--json",
            "--sort",
            "id",
            "--max-count",
            "1",
        ],
    );
    assert!(limited.status.success(), "stderr: {}", stderr(&limited));
    let limited_doc: serde_json::Value = serde_json::from_str(&stdout(&limited)).expect("json");
    assert_eq!(limited_doc["drafts"].as_array().map(Vec::len), Some(1));
    assert_eq!(limited_doc["nextSkip"], 1);

    let missing_view = run(&project, &["draft", "view", "99"]);
    assert!(missing_view.status.success());
    assert!(
        stderr(&missing_view).contains("Draft 99 not found."),
        "{}",
        stderr(&missing_view)
    );
    let missing_title = run(&project, &["draft", "create"]);
    assert!(!missing_title.status.success());
    assert_eq!(
        stderr(&missing_title),
        "error: missing required argument 'title'\nRun with --help to see accepted fields and examples.\n"
    );
    let invalid_status = run(&project, &["draft", "edit", "1", "--status", "To Do"]);
    assert!(!invalid_status.status.success());
    assert!(
        stderr(&invalid_status).contains("Invalid status: To Do. Valid statuses are: Draft"),
        "{}",
        stderr(&invalid_status)
    );
    assert!(stderr(&invalid_status).contains("No changes were applied."));
    let complete = run(&project, &["task", "complete", "1"]);
    assert!(!complete.status.success());
    assert_eq!(
        stderr(&complete),
        "backlog task complete was removed. Use backlog task archive <id>.\n"
    );
    let complete_json = run(&project, &["task", "complete", "--json"]);
    assert!(!complete_json.status.success());
    assert!(stderr(&complete_json).contains("error: unknown option '--json'"));
    let create_draft_status = run(
        &project,
        &["task", "create", "--status", "Draft", "Status Draft"],
    );
    assert!(
        create_draft_status.status.success(),
        "stderr: {}",
        stderr(&create_draft_status)
    );
    assert!(project
        .join("backlog/drafts/draft-3 - Status-Draft.md")
        .is_file());
}
