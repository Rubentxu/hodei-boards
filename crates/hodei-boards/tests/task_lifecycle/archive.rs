//! Archive, restore and delete of archived tasks: archiving
//! keeps the record bytes and restore returns the same
//! record (archived records stay read-only meanwhile),
//! deleting refuses active tasks and parents with subtasks
//! while cleaning links in tasks, archives and drafts, and
//! a partial cleanup failure reports applied effects and
//! keeps the target until the retry. The shared fixtures
//! live in the parent module.

use super::*;

const ARCHIVED_TASK: &str = r#"---
id: TASK-1
title: Archived Task
status: In Progress
assignee: [@alex]
created_date: '2026-01-01T00:00:00Z'
labels: [keep]
dependencies: []
approval:
  state: approved
---

## Description

Archived body.

## Extra Notes

Keep this section.
"#;

#[test]
fn archive_keeps_bytes_and_restore_returns_the_same_record() {
    let project = unique_project("archive-restore", true);
    write_file(
        &project,
        "backlog/tasks/task-1 - Archived-Task.md",
        ARCHIVED_TASK,
    );

    let archive = run(&project, &["task", "archive", "1"]);
    assert!(archive.status.success(), "stderr: {}", stderr(&archive));
    assert!(stdout(&archive).contains("Archived task TASK-1"));
    assert!(!project
        .join("backlog/tasks/task-1 - Archived-Task.md")
        .exists());
    assert!(project
        .join("backlog/archive/tasks/task-1 - Archived-Task.md")
        .is_file());
    assert_eq!(
        read(&project, "backlog/archive/tasks/task-1 - Archived-Task.md"),
        ARCHIVED_TASK
    );

    // Archived records are read-only and the refusal names the restore command.
    let edit = run(&project, &["task", "edit", "1", "--description", "Nope"]);
    assert!(!edit.status.success());
    let edit_err = stderr(&edit);
    assert!(
        edit_err.contains("Task TASK-1 is archived. Archived tasks are read-only."),
        "{edit_err}"
    );
    assert!(
        edit_err.contains("backlog task restore TASK-1"),
        "{edit_err}"
    );
    assert_eq!(
        read(&project, "backlog/archive/tasks/task-1 - Archived-Task.md"),
        ARCHIVED_TASK
    );

    let archive_again = run(&project, &["task", "archive", "1"]);
    assert!(!archive_again.status.success());
    assert!(
        stderr(&archive_again).contains("read-only"),
        "{}",
        stderr(&archive_again)
    );

    let restore = run(&project, &["task", "restore", "1"]);
    assert!(restore.status.success(), "stderr: {}", stderr(&restore));
    assert!(stdout(&restore).contains("Restored task TASK-1"));
    assert!(!project
        .join("backlog/archive/tasks/task-1 - Archived-Task.md")
        .exists());
    assert_eq!(
        read(&project, "backlog/tasks/task-1 - Archived-Task.md"),
        ARCHIVED_TASK
    );

    let restore_again = run(&project, &["task", "restore", "1"]);
    assert!(!restore_again.status.success());
    assert!(
        stderr(&restore_again).contains("Task TASK-1 is not archived. It is already on the board."),
        "{}",
        stderr(&restore_again)
    );
    let missing = run(&project, &["task", "restore", "99"]);
    assert!(!missing.status.success());
    assert!(
        stderr(&missing).contains("Task 99 not found."),
        "{}",
        stderr(&missing)
    );
}

#[test]
fn delete_refuses_active_tasks_and_cleans_links_in_tasks_and_drafts() {
    let project = unique_project("delete-cleanup", true);
    write_file(
        &project,
        "backlog/tasks/task-2 - Active Dependent.md",
        r#"---
id: TASK-2
title: Active Dependent
status: To Do
assignee: []
created_date: '2026-01-01T00:00:00Z'
labels: []
dependencies: [TASK-1, TASK-4]
references: [TASK-1, https://example.invalid/active]
---

## Description

Active dependent.
"#,
    );
    write_file(
        &project,
        "backlog/archive/tasks/task-1 - Target.md",
        r#"---
id: TASK-1
title: Target
status: Done
assignee: []
created_date: '2026-01-01T00:00:00Z'
labels: []
dependencies: []
---

## Description

Target.
"#,
    );
    write_file(
        &project,
        "backlog/archive/tasks/task-3 - Archived Dependent.md",
        r#"---
id: TASK-3
title: Archived Dependent
status: Done
assignee: []
created_date: '2026-01-01T00:00:00Z'
labels: []
dependencies: [TASK-1]
references: [TASK-1, https://example.invalid/archived]
---

## Description

Archived dependent.
"#,
    );
    write_file(
        &project,
        "backlog/tasks/task-4 - Unrelated.md",
        r#"---
id: TASK-4
title: Unrelated
status: To Do
assignee: []
created_date: '2026-01-01T00:00:00Z'
labels: []
dependencies: []
---

## Description

Unrelated.
"#,
    );
    write_file(
        &project,
        "backlog/drafts/draft-1 - Legacy Draft.md",
        r#"---
id: DRAFT-1
title: Legacy Draft
status: Draft
assignee: []
created_date: '2026-01-01T00:00:00Z'
labels: []
dependencies: [TASK-1]
references: [TASK-1, https://example.invalid/draft]
---

## Description

Legacy draft.

## Extra Notes

Keep this section.
"#,
    );
    write_file(
        &project,
        "backlog/drafts/draft-2 - Other.md",
        r#"---
id: DRAFT-2
title: Other
status: Draft
assignee: []
created_date: '2026-01-01T00:00:00Z'
labels: []
dependencies: []
---

## Description

Other draft.
"#,
    );

    // Deleting a task that is still on the board is refused and changes nothing.
    let before = collect_files(&project);
    let active_refusal = run(&project, &["task", "delete", "2"]);
    assert!(!active_refusal.status.success());
    assert!(
        stderr(&active_refusal).contains(
            "Task TASK-2 is not archived. A task must be archived before it can be deleted."
        ),
        "{}",
        stderr(&active_refusal)
    );
    assert_eq!(collect_files(&project), before);

    let delete = run(&project, &["task", "delete", "1"]);
    assert!(delete.status.success(), "stderr: {}", stderr(&delete));
    let output = stdout(&delete);
    assert!(output.contains("Deleted task TASK-1"), "{output}");
    assert!(
        output.contains("Removed references to TASK-1 from TASK-2, TASK-3, DRAFT-1"),
        "{output}"
    );
    assert!(!project
        .join("backlog/archive/tasks/task-1 - Target.md")
        .exists());

    let active = read(&project, "backlog/tasks/task-2 - Active Dependent.md");
    assert!(active.contains("dependencies:\n  - TASK-4"), "{active}");
    assert!(
        active.contains("references:\n  - https://example.invalid/active"),
        "{active}"
    );
    assert!(!active.contains("TASK-1"), "{active}");
    let archived = read(
        &project,
        "backlog/archive/tasks/task-3 - Archived Dependent.md",
    );
    assert!(archived.contains("dependencies: []"), "{archived}");
    assert!(
        archived.contains("references:\n  - https://example.invalid/archived"),
        "{archived}"
    );
    assert!(!archived.contains("TASK-1"), "{archived}");
    // The cleaned draft is saved under its canonical name, keeping metadata and sections.
    assert!(!project
        .join("backlog/drafts/draft-1 - Legacy Draft.md")
        .exists());
    let draft = read(&project, "backlog/drafts/draft-1 - Legacy-Draft.md");
    assert!(draft.contains("id: DRAFT-1"), "{draft}");
    assert!(draft.contains("dependencies: []"), "{draft}");
    assert!(
        draft.contains("references:\n  - https://example.invalid/draft"),
        "{draft}"
    );
    assert!(draft.contains("## Extra Notes"), "{draft}");
    assert!(draft.contains("Keep this section."), "{draft}");
    assert!(!draft.contains("TASK-1"), "{draft}");
    let unrelated = read(&project, "backlog/drafts/draft-2 - Other.md");
    assert!(unrelated.contains("Other draft."), "{unrelated}");
}

#[test]
fn delete_refuses_parent_with_subtasks_in_tasks_archives_and_drafts() {
    let project = unique_project("delete-subtasks", true);
    write_file(
        &project,
        "backlog/archive/tasks/task-1 - Parent.md",
        "---\nid: TASK-1\ntitle: Parent\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nParent.\n",
    );
    write_file(
        &project,
        "backlog/tasks/task-1.1 - Child.md",
        "---\nid: TASK-1.1\ntitle: Child\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nparent_task_id: TASK-1\n---\n\n## Description\n\nChild.\n",
    );
    write_file(
        &project,
        "backlog/drafts/draft-1 - Draft Child.md",
        "---\nid: DRAFT-1\ntitle: Draft Child\nstatus: Draft\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nparent_task_id: TASK-1\n---\n\n## Description\n\nDraft child.\n",
    );
    let damaged = "---\nid: DRAFT-2\ntitle: Broken\nstatus: Draft\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies:\n  - { nested: true }\n---\n\n## Description\n\nBroken.\n";
    write_file(&project, "backlog/drafts/draft-2 - Broken.md", damaged);

    let before = collect_files(&project);
    let blocked = run(&project, &["task", "delete", "1"]);
    assert!(!blocked.status.success());
    let error = stderr(&blocked);
    assert!(
        error.contains("Task TASK-1 cannot be deleted while its subtasks exist:"),
        "{error}"
    );
    assert!(error.contains("DRAFT-1"), "{error}");
    assert!(error.contains("TASK-1.1"), "{error}");
    assert_eq!(collect_files(&project), before);

    // Archived subtasks still block the delete.
    let archive_child = run(&project, &["task", "archive", "1.1"]);
    assert!(
        archive_child.status.success(),
        "stderr: {}",
        stderr(&archive_child)
    );
    let blocked_archived = run(&project, &["task", "delete", "1"]);
    assert!(!blocked_archived.status.success());
    assert!(
        stderr(&blocked_archived).contains("TASK-1.1"),
        "{}",
        stderr(&blocked_archived)
    );
    let delete_child = run(&project, &["task", "delete", "1.1"]);
    assert!(
        delete_child.status.success(),
        "stderr: {}",
        stderr(&delete_child)
    );

    // The draft child still blocks and is named even while another draft is damaged.
    let blocked_draft = run(&project, &["task", "delete", "1"]);
    assert!(!blocked_draft.status.success());
    assert!(
        stderr(&blocked_draft).contains("DRAFT-1"),
        "{}",
        stderr(&blocked_draft)
    );
    assert!(
        !stderr(&blocked_draft).contains("TASK-1.1"),
        "{}",
        stderr(&blocked_draft)
    );

    // Promoting the draft child keeps the parent link, so the parent stays protected.
    // The deleted subtask ID TASK-1.1 is free again, so the promoted child reuses it.
    let promote = run(&project, &["draft", "promote", "1"]);
    assert!(promote.status.success(), "stderr: {}", stderr(&promote));
    assert!(project
        .join("backlog/tasks/task-1.1 - Draft-Child.md")
        .is_file());
    let blocked_promoted = run(&project, &["task", "delete", "1"]);
    assert!(!blocked_promoted.status.success());
    assert!(
        stderr(&blocked_promoted).contains("TASK-1.1"),
        "{}",
        stderr(&blocked_promoted)
    );
    let archive_promoted = run(&project, &["task", "archive", "1.1"]);
    assert!(
        archive_promoted.status.success(),
        "stderr: {}",
        stderr(&archive_promoted)
    );
    let delete_promoted = run(&project, &["task", "delete", "1.1"]);
    assert!(
        delete_promoted.status.success(),
        "stderr: {}",
        stderr(&delete_promoted)
    );

    // With no children left the parent deletes; the damaged draft is untouched.
    let delete_parent = run(&project, &["task", "delete", "1"]);
    assert!(
        delete_parent.status.success(),
        "stderr: {}",
        stderr(&delete_parent)
    );
    assert!(!project
        .join("backlog/archive/tasks/task-1 - Parent.md")
        .exists());
    assert_eq!(
        read(&project, "backlog/drafts/draft-2 - Broken.md"),
        damaged
    );
}

#[cfg(unix)]
#[test]
fn delete_partial_cleanup_failure_reports_applied_effects_and_keeps_target() {
    let project = unique_project("partial-delete", true);
    write_file(
        &project,
        "backlog/archive/tasks/task-1 - Target.md",
        "---\nid: TASK-1\ntitle: Target\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nTarget.\n",
    );
    write_file(
        &project,
        "backlog/tasks/task-2 - Active Dependent.md",
        "---\nid: TASK-2\ntitle: Active Dependent\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-1]\n---\n\n## Description\n\nActive dependent.\n",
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
    let failed = run(&project, &["task", "delete", "1"]);
    set_dir_mode(&archive_dir, 0o755);
    assert!(
        !failed.status.success(),
        "delete must not report false success"
    );
    let error = stderr(&failed);
    assert!(
        error.contains("Cleaning references to TASK-1 failed at TASK-3"),
        "{error}"
    );
    assert!(
        error.contains("references were already removed from TASK-2"),
        "{error}"
    );
    // The target is still the single archived copy and the first cleanup persisted.
    assert!(project
        .join("backlog/archive/tasks/task-1 - Target.md")
        .is_file());
    let active = read(&project, "backlog/tasks/task-2 - Active Dependent.md");
    assert!(!active.contains("TASK-1"), "{active}");
    let archived = read(
        &project,
        "backlog/archive/tasks/task-3 - Archived Dependent.md",
    );
    assert!(archived.contains("TASK-1"), "{archived}");

    let retry = run(&project, &["task", "delete", "1"]);
    assert!(retry.status.success(), "stderr: {}", stderr(&retry));
    assert!(stdout(&retry).contains("Deleted task TASK-1"));
    assert!(stdout(&retry).contains("Removed references to TASK-1 from TASK-3"));
    assert!(!project
        .join("backlog/archive/tasks/task-1 - Target.md")
        .exists());
    let cleaned = read(
        &project,
        "backlog/archive/tasks/task-3 - Archived Dependent.md",
    );
    assert!(!cleaned.contains("TASK-1"), "{cleaned}");
}
