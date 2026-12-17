//! Integration tests for the HDB-9 task and draft lifecycle:
//! draft cycle, archive/restore, delete cleanup, worktree-aware ID allocation,
//! lock contention, partial-failure receipts and CLI error parity.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn config(filesystem_only: bool) -> String {
    format!(
        "project_name: \"Lifecycle Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: {filesystem_only}\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n"
    )
}

fn unique_project(tag: &str, filesystem_only: bool) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb9-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/drafts",
        "backlog/archive/tasks",
        "backlog/archive/drafts",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(root.join("backlog/config.yml"), config(filesystem_only)).expect("write config");
    root
}

fn write_file(project: &Path, relative: &str, content: &str) -> PathBuf {
    let path = project.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(&path, content).expect("write fixture");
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

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn read(project: &Path, relative: &str) -> String {
    fs::read_to_string(project.join(relative)).expect("read file")
}

fn collect_files(root: &Path) -> BTreeSet<PathBuf> {
    fn visit(base: &Path, current: &Path, found: &mut BTreeSet<PathBuf>) {
        for entry in fs::read_dir(current).expect("read dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.is_dir() {
                visit(base, &path, found);
            } else if path.is_file() {
                found.insert(path.strip_prefix(base).expect("relative").to_path_buf());
            }
        }
    }
    let mut found = BTreeSet::new();
    visit(root, root, &mut found);
    found
}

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

fn git(project: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .current_dir(project)
        .args(args)
        .output()
        .expect("run git")
}

#[test]
fn worktree_information_through_git_port_reserves_task_ids() {
    let project = unique_project("worktree-ids", true);
    write_file(
        &project,
        "backlog/tasks/task-1 - Local One.md",
        "---\nid: TASK-1\ntitle: Local One\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nOne.\n",
    );
    write_file(
        &project,
        "backlog/tasks/task-2 - Local Two.md",
        "---\nid: TASK-2\ntitle: Local Two\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nTwo.\n",
    );

    for args in [
        vec!["init", "-q", "-b", "main"],
        vec!["config", "user.name", "Hodei Test"],
        vec!["config", "user.email", "test@example.invalid"],
        vec!["add", "-A"],
        vec!["commit", "-q", "-m", "chore(test): baseline"],
    ] {
        let result = git(&project, &args);
        assert!(
            result.status.success(),
            "git {:?} failed: {}",
            args,
            stderr(&result)
        );
    }
    let worktree = project.parent().expect("parent").join(format!(
        "{}-sibling-worktree",
        project
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("hodei")
    ));
    let _ = fs::remove_dir_all(&worktree);
    let add = git(
        &project,
        &[
            "worktree",
            "add",
            "-q",
            worktree.to_str().expect("worktree path"),
            "-b",
            "sibling-branch",
        ],
    );
    assert!(
        add.status.success(),
        "git worktree add failed: {}",
        stderr(&add)
    );
    let wt = worktree.as_path();
    for dir in [
        "backlog/tasks",
        "backlog/drafts",
        "backlog/archive/tasks",
        "backlog/archive/drafts",
    ] {
        fs::create_dir_all(wt.join(dir)).expect("create worktree dir");
    }
    fs::write(
        wt.join("backlog/tasks/task-5 - Worktree Five.md"),
        "---\nid: TASK-5\ntitle: Worktree Five\nstatus: To Do\n---\n",
    )
    .expect("write worktree task");
    fs::write(
        wt.join("backlog/archive/tasks/task-9 - Worktree Archived.md"),
        "---\nid: TASK-9\ntitle: Worktree Archived\nstatus: Done\n---\n",
    )
    .expect("write worktree archived task");

    // filesystem_only true ignores worktree metadata: local IDs are 1 and 2.
    let gate_on = run(&project, &["task", "create", "Gate On"]);
    assert!(gate_on.status.success(), "stderr: {}", stderr(&gate_on));
    assert!(
        stdout(&gate_on).contains("Created task TASK-3"),
        "{}",
        stdout(&gate_on)
    );
    assert!(project.join("backlog/tasks/task-3 - Gate-On.md").is_file());

    // With the gate off the port reserves the worktree IDs 5 and 9, so the next is 10.
    fs::write(project.join("backlog/config.yml"), config(false)).expect("rewrite config");
    let gate_off = run(&project, &["task", "create", "Gate Off"]);
    assert!(gate_off.status.success(), "stderr: {}", stderr(&gate_off));
    assert!(
        stdout(&gate_off).contains("Created task TASK-10"),
        "{}",
        stdout(&gate_off)
    );
    assert!(project
        .join("backlog/tasks/task-10 - Gate-Off.md")
        .is_file());

    // Draft promotion uses the same allocator and therefore the same reservation.
    let draft = run(&project, &["draft", "create", "Draft Promote"]);
    assert!(draft.status.success(), "stderr: {}", stderr(&draft));
    let promote = run(&project, &["draft", "promote", "1"]);
    assert!(promote.status.success(), "stderr: {}", stderr(&promote));
    assert!(project
        .join("backlog/tasks/task-11 - Draft-Promote.md")
        .is_file());

    let _ = git(
        &project,
        &[
            "worktree",
            "remove",
            "--force",
            worktree.to_str().expect("worktree path"),
        ],
    );
    let _ = fs::remove_dir_all(&worktree);
}

fn lock_dir(project: &Path, name: &str) -> PathBuf {
    let path = project.join("backlog/.locks").join(name);
    fs::create_dir_all(&path).expect("create lock directory");
    path
}

#[test]
fn lock_contention_fails_without_changing_files() {
    let project = unique_project("contention", true);
    write_file(
        &project,
        "backlog/archive/tasks/task-1 - Target.md",
        "---\nid: TASK-1\ntitle: Target\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nTarget.\n",
    );
    write_file(
        &project,
        "backlog/tasks/task-2 - Dependent.md",
        "---\nid: TASK-2\ntitle: Dependent\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-1]\n---\n\n## Description\n\nDependent.\n",
    );
    write_file(
        &project,
        "backlog/drafts/draft-1 - Draft One.md",
        "---\nid: DRAFT-1\ntitle: Draft One\nstatus: Draft\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-1]\n---\n\n## Description\n\nDraft dependent.\n",
    );

    let task_lock = lock_dir(&project, "task-task-2");
    let before = collect_files(&project);
    let output = run(&project, &["task", "delete", "1"]);
    assert!(!output.status.success(), "delete must fail on contention");
    assert!(
        stderr(&output).contains("TASK-2 is being modified by another process"),
        "{}",
        stderr(&output)
    );
    assert_eq!(collect_files(&project), before, "delete changed files");
    fs::remove_dir_all(&task_lock).expect("remove task lock");

    // Demote needs an active target; its dependent lock also fails closed.
    let active = unique_project("contention-demote", true);
    write_file(
        &active,
        "backlog/tasks/task-1 - Target.md",
        "---\nid: TASK-1\ntitle: Target\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nTarget.\n",
    );
    write_file(
        &active,
        "backlog/tasks/task-2 - Dependent.md",
        "---\nid: TASK-2\ntitle: Dependent\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-1]\n---\n\n## Description\n\nDependent.\n",
    );
    let demote_lock = lock_dir(&active, "task-task-2");
    let active_before = collect_files(&active);
    let demote = run(&active, &["task", "demote", "1"]);
    assert!(!demote.status.success(), "demote must fail on contention");
    assert!(
        stderr(&demote).contains("TASK-2 is being modified by another process"),
        "{}",
        stderr(&demote)
    );
    assert_eq!(
        collect_files(&active),
        active_before,
        "demote changed files"
    );
    fs::remove_dir_all(demote_lock).expect("remove demote lock");

    let draft_lock = lock_dir(&project, "draft-draft-1");
    for args in [
        vec!["draft", "edit", "1", "--title", "Changed"],
        vec!["draft", "archive", "1"],
        vec!["draft", "promote", "1"],
        vec!["task", "delete", "1"],
    ] {
        let output = run(&project, &args);
        assert!(!output.status.success(), "{args:?} must fail on contention");
        assert!(
            stderr(&output).contains("DRAFT-1 is being modified by another process"),
            "{args:?}: {}",
            stderr(&output)
        );
        assert_eq!(collect_files(&project), before, "{args:?} changed files");
    }
    let edit = run(&project, &["draft", "edit", "1", "--title", "Changed"]);
    assert!(
        stderr(&edit).contains("No changes were applied."),
        "{}",
        stderr(&edit)
    );
    fs::remove_dir_all(&draft_lock).expect("remove draft lock");
}

#[cfg(unix)]
fn set_dir_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set dir mode");
}

#[cfg(unix)]
fn probe_writable(dir: &Path) -> bool {
    let probe = dir.join(".write-probe");
    match fs::write(&probe, b"x") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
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
