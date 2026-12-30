//! Integration tests for PAR-04 content editing: indexed criteria, sections,
//! comments, marker safety and mixed batch updates.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::{parse_task, Task};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = r#"project_name: "Content Edit Tests"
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
definition_of_done:
  - "Tests pass"
  - "Docs updated"
"#;

const EDITABLE_TASK: &str = r#"---
id: TASK-1
title: Original
status: To Do
assignee: []
created_date: '2026-01-01T00:00:00Z'
labels: []
dependencies: []
custom_field: keep-me
---

## Description

Intro paragraph.

```markdown
<!-- AC:BEGIN -->
- [ ] #1 example in fence
<!-- AC:END -->
```

Inline mention of <!-- SECTION:NOTES:END --> stays literal.

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 first
- [x] #2 second
<!-- AC:END -->

## Definition of Done
<!-- DOD:BEGIN -->
- [ ] #1 tests
<!-- DOD:END -->

## Implementation Plan

<!-- SECTION:PLAN:BEGIN -->
Plan one
<!-- SECTION:PLAN:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Notes one
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Summary one
<!-- SECTION:FINAL_SUMMARY:END -->
"#;

const SECOND_TASK: &str = r#"---
id: TASK-2
title: Second
status: To Do
assignee: []
created_date: '2026-01-01T00:00:00Z'
labels: []
dependencies: []
---

## Description

Second body.
"#;

const LEGACY_TASK: &str = r#"---
id: TASK-2
title: Legacy
status: To Do
assignee: []
created_date: '2026-01-01T00:00:00Z'
labels: []
dependencies: []
custom_field: keep-me
---

Intro body before legacy sections.

## Acceptance Criteria
- [ ] alpha
- [x] beta
- [ ] gamma

## Implementation Plan
Legacy plan text

## Implementation Notes
Legacy notes text

## Comments

---

author: bob
created: 2026-01-01 10:00

hello legacy

---
"#;

fn unique_project(tag: &str, config: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-content-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(root.join("backlog/tasks")).expect("create tasks dir");
    fs::create_dir_all(root.join("backlog/archive/tasks")).expect("create archive dir");
    fs::write(root.join("backlog/config.yml"), config).expect("write config");
    root
}

fn write_task(project: &Path, name: &str, content: &str) -> PathBuf {
    let path = project.join("backlog/tasks").join(name);
    fs::write(&path, content).expect("write task fixture");
    path
}

fn run(project: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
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

fn read_task(path: &Path) -> Task {
    let content = fs::read_to_string(path).expect("read task");
    parse_task(&content, Some(path)).expect("parse task")
}

fn texts_and_checks(task: &Task) -> Vec<(u32, String, bool)> {
    task.acceptance_criteria_items
        .iter()
        .map(|item| (item.index, item.text.clone(), item.checked))
        .collect()
}

#[test]
fn create_applies_definition_of_done_defaults_and_respects_opt_out() {
    let project = unique_project("defaults", CONFIG);
    let created = run(&project, &["task", "create", "With Defaults"]);
    assert!(created.status.success(), "{}", stderr(&created));
    let first = read_task(&project.join("backlog/tasks/task-1 - With-Defaults.md"));
    let defaults: Vec<(u32, String, bool)> = first
        .definition_of_done_items
        .iter()
        .map(|item| (item.index, item.text.clone(), item.checked))
        .collect();
    assert_eq!(
        defaults,
        vec![
            (1, "Tests pass".to_string(), false),
            (2, "Docs updated".to_string(), false),
        ]
    );

    let opt_out = run(
        &project,
        &["task", "create", "No Defaults", "--no-dod-defaults"],
    );
    assert!(opt_out.status.success(), "{}", stderr(&opt_out));
    let second = read_task(&project.join("backlog/tasks/task-2 - No-Defaults.md"));
    assert!(second.definition_of_done_items.is_empty());
}

#[test]
fn edit_checklist_ops_preserve_indices_checks_and_fences() {
    let project = unique_project("checklist", CONFIG);
    let path = write_task(&project, "task-1 - Original.md", EDITABLE_TASK);

    let added = run(
        &project,
        &[
            "task",
            "edit",
            "1",
            "--ac",
            "third",
            "--check-ac",
            "3",
            "--uncheck-ac",
            "2",
        ],
    );
    assert!(added.status.success(), "{}", stderr(&added));
    let task = read_task(&path);
    assert_eq!(
        texts_and_checks(&task),
        vec![
            (1, "first".to_string(), false),
            (2, "second".to_string(), false),
            (3, "third".to_string(), true),
        ]
    );
    assert_eq!(
        task.unknown_fields.get("custom_field").map(String::as_str),
        Some("keep-me")
    );
    let after_add = fs::read_to_string(&path).expect("read");
    assert!(after_add.contains("<!-- AC:BEGIN -->\n- [ ] #1 example in fence\n<!-- AC:END -->"));
    assert!(after_add.contains("Inline mention of <!-- SECTION:NOTES:END --> stays literal."));

    let removed = run(&project, &["task", "edit", "1", "--remove-ac", "2"]);
    assert!(removed.status.success(), "{}", stderr(&removed));
    let task = read_task(&path);
    assert_eq!(
        texts_and_checks(&task),
        vec![
            (1, "first".to_string(), false),
            (2, "third".to_string(), true),
        ]
    );

    let before_error = fs::read(&path).expect("read bytes");
    let missing = run(&project, &["task", "edit", "1", "--remove-ac", "9"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        stderr(&missing).contains("Acceptance criterion #9 not found. Available indexes: #1-#2.")
    );
    assert!(stderr(&missing).contains("No changes were applied."));
    assert_eq!(fs::read(&path).expect("read bytes"), before_error);

    let invalid = run(&project, &["task", "edit", "1", "--check-ac", "zero"]);
    assert_eq!(invalid.status.code(), Some(1));
    assert!(stderr(&invalid)
        .contains("Invalid index: zero. Index must be a positive number (1-based)."));
    assert_eq!(fs::read(&path).expect("read bytes"), before_error);
}

#[test]
fn edit_sections_comments_and_rejections_keep_outside_content() {
    let project = unique_project("sections", CONFIG);
    let path = write_task(&project, "task-1 - Original.md", EDITABLE_TASK);

    let edited = run(
        &project,
        &[
            "task",
            "edit",
            "1",
            "--plan",
            "Plan two",
            "--append-plan",
            "More plan",
            "--notes",
            "Notes two",
            "--append-notes",
            "More notes",
            "--comment",
            "Review note",
            "--comment-author",
            "alice",
            "--final-summary",
            "Summary two",
            "--append-final-summary",
            "Tail summary",
        ],
    );
    assert!(edited.status.success(), "{}", stderr(&edited));
    let task = read_task(&path);
    assert_eq!(
        task.implementation_plan.as_deref(),
        Some("Plan two\n\nMore plan")
    );
    assert_eq!(
        task.implementation_notes.as_deref(),
        Some("Notes two\n\nMore notes")
    );
    assert_eq!(
        task.final_summary.as_deref(),
        Some("Summary two\n\nTail summary")
    );
    assert_eq!(task.comments.len(), 1);
    assert_eq!(task.comments[0].index, 1);
    assert_eq!(task.comments[0].body, "Review note");
    assert_eq!(task.comments[0].author.as_deref(), Some("alice"));
    assert!(!task.comments[0].created_date.is_empty());
    let raw = fs::read_to_string(&path).expect("read");
    assert!(raw.contains(
        "```markdown\n<!-- AC:BEGIN -->\n- [ ] #1 example in fence\n<!-- AC:END -->\n```"
    ));
    assert!(raw.contains("Inline mention of <!-- SECTION:NOTES:END --> stays literal."));

    let second = run(
        &project,
        &["task", "edit", "1", "--comment", "Second comment"],
    );
    assert!(second.status.success(), "{}", stderr(&second));
    let task = read_task(&path);
    assert_eq!(task.comments.len(), 2);
    assert_eq!(task.comments[1].index, 2);
    assert_eq!(task.comments[1].author, None);

    let cleared = run(&project, &["task", "edit", "1", "--clear-final-summary"]);
    assert!(cleared.status.success(), "{}", stderr(&cleared));
    let task = read_task(&path);
    assert_eq!(task.final_summary, None);

    let before_error = fs::read(&path).expect("read bytes");
    let marker = run(
        &project,
        &[
            "task",
            "edit",
            "1",
            "--notes",
            "<!-- SECTION:NOTES:BEGIN -->",
        ],
    );
    assert_eq!(marker.status.code(), Some(1));
    assert!(stderr(&marker).contains(
        "Implementation Notes content cannot contain the reserved marker line \"<!-- SECTION:NOTES:BEGIN -->\"."
    ));
    assert_eq!(fs::read(&path).expect("read bytes"), before_error);

    let append_marker = run(
        &project,
        &[
            "task",
            "edit",
            "1",
            "--append-notes",
            "leading\n<!-- SECTION:NOTES:END -->",
        ],
    );
    assert_eq!(append_marker.status.code(), Some(1));
    assert!(stderr(&append_marker).contains("reserved marker line"));
    assert_eq!(fs::read(&path).expect("read bytes"), before_error);

    let delimiter = run(
        &project,
        &["task", "edit", "1", "--comment", "first\n---\nsecond"],
    );
    assert_eq!(delimiter.status.code(), Some(1));
    assert!(stderr(&delimiter)
        .contains("Comment body cannot contain standalone '---' delimiter lines."));
    assert_eq!(fs::read(&path).expect("read bytes"), before_error);

    let literal = run(
        &project,
        &[
            "task",
            "edit",
            "1",
            "--notes",
            "The section ends at <!-- SECTION:NOTES:END --> on disk.\n\n <!-- SECTION:NOTES:END -->\n\n```\n<!-- SECTION:DESCRIPTION:BEGIN -->\nstill fenced\n```",
        ],
    );
    assert!(literal.status.success(), "{}", stderr(&literal));
    let task = read_task(&path);
    let notes = task.implementation_notes.expect("notes");
    assert!(notes.contains("The section ends at <!-- SECTION:NOTES:END --> on disk."));
    assert!(notes.contains("still fenced"));
    let appended = run(
        &project,
        &[
            "task",
            "edit",
            "1",
            "--append-notes",
            "APPENDED AFTER LITERAL",
        ],
    );
    assert!(appended.status.success(), "{}", stderr(&appended));
    let task = read_task(&path);
    assert_eq!(
        task.implementation_notes.as_deref(),
        Some(format!("{notes}\n\nAPPENDED AFTER LITERAL").as_str())
    );
}

#[test]
fn batch_edit_applies_valid_tasks_and_reports_failures() {
    let project = unique_project("batch", CONFIG);
    let first = write_task(&project, "task-1 - Original.md", EDITABLE_TASK);
    let second = write_task(&project, "task-2 - Second.md", SECOND_TASK);

    let mixed = run(
        &project,
        &["task", "edit", "1", "2", "3", "--status", "In Progress"],
    );
    assert_eq!(mixed.status.code(), Some(1));
    let out = stdout(&mixed);
    assert!(out.contains("Updated task TASK-1\n"), "{out}");
    assert!(out.contains("Updated task TASK-2\n"), "{out}");
    let err = stderr(&mixed);
    assert!(
        err.contains("Failed to update 3: Task 3 not found."),
        "{err}"
    );
    assert_eq!(read_task(&first).status, "In Progress");
    assert_eq!(read_task(&second).status, "In Progress");
    assert!(!project.join("backlog/tasks/task-3 - Missing.md").exists());

    let missing = run(&project, &["task", "edit", "7", "8", "--status", "Done"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stdout(&missing).is_empty());
    let err = stderr(&missing);
    assert!(err.contains("Task 7 not found."), "{err}");
    assert!(err.contains("Task 8 not found."), "{err}");
    assert!(err.contains("No changes were applied."), "{err}");

    let no_field = run(&project, &["task", "edit", "1", "2"]);
    assert_eq!(no_field.status.code(), Some(1));
    assert!(stderr(&no_field).contains("Cannot edit 2 tasks without any field flag."));

    let per_task = run(&project, &["task", "edit", "1", "2", "--title", "Renamed"]);
    assert_eq!(per_task.status.code(), Some(1));
    assert!(stderr(&per_task).contains("Cannot use --title with more than one task ID."));

    let deduped = run(
        &project,
        &["task", "edit", "1", "01", "TASK-1", "--status", "Done"],
    );
    assert!(deduped.status.success(), "{}", stderr(&deduped));
    assert_eq!(stdout(&deduped), "Updated task TASK-1\n");
    assert_eq!(read_task(&first).status, "Done");
}

#[test]
fn legacy_sections_migrate_and_malformed_marks_fail_closed() {
    let project = unique_project("legacy", CONFIG);
    let path = write_task(&project, "task-2 - Legacy.md", LEGACY_TASK);

    let edited = run(
        &project,
        &[
            "task",
            "edit",
            "2",
            "--check-ac",
            "2",
            "--append-notes",
            "Legacy append",
            "--comment",
            "Legacy comment",
            "--comment-author",
            "bob",
        ],
    );
    assert!(edited.status.success(), "{}", stderr(&edited));
    let task = read_task(&path);
    assert_eq!(
        texts_and_checks(&task),
        vec![
            (1, "alpha".to_string(), false),
            (2, "beta".to_string(), true),
            (3, "gamma".to_string(), false),
        ]
    );
    assert_eq!(
        task.implementation_notes.as_deref(),
        Some("Legacy notes text\n\nLegacy append")
    );
    assert_eq!(
        task.unknown_fields.get("custom_field").map(String::as_str),
        Some("keep-me")
    );
    let comments: Vec<_> = task
        .comments
        .iter()
        .map(|comment| {
            (
                comment.index,
                comment.body.as_str(),
                comment.author.as_deref(),
            )
        })
        .collect();
    assert_eq!(comments, vec![(1, "Legacy comment", Some("bob"))]);

    let removed = run(&project, &["task", "edit", "2", "--remove-ac", "1"]);
    assert!(removed.status.success(), "{}", stderr(&removed));
    let task = read_task(&path);
    assert_eq!(
        texts_and_checks(&task),
        vec![
            (1, "beta".to_string(), true),
            (2, "gamma".to_string(), false),
        ]
    );

    let malformed_project = unique_project("marks", CONFIG);
    let malformed = malformed_project.join("backlog/tasks/task-1 - Bad.md");
    let malformed_content = EDITABLE_TASK.replace("- [ ] #1 first", "- [~] #1 bad");
    fs::write(&malformed, malformed_content).expect("write malformed task");
    let before = fs::read(&malformed).expect("read bytes");
    let failed = run(
        &malformed_project,
        &["task", "edit", "1", "--check-ac", "1"],
    );
    assert_eq!(failed.status.code(), Some(1));
    assert!(
        stderr(&failed).contains("Invalid Acceptance Criteria checkbox mark"),
        "{}",
        stderr(&failed)
    );
    assert_eq!(fs::read(&malformed).expect("read bytes"), before);
}

#[test]
fn edit_multiline_definition_of_done_is_rejected_without_mutating() {
    // HDB-338: creation already rejected multiline DoD items through
    // the single-line normalisation; editing only trimmed them, so a
    // newline wrote an orphan line that rereading could not see.
    let project = unique_project("dod-multiline", CONFIG);
    let path = write_task(&project, "task-1 - Original.md", EDITABLE_TASK);
    let before = fs::read(&path).expect("read bytes");

    let rejected = run(
        &project,
        &["task", "edit", "1", "--dod", "line one\nline two"],
    );
    assert_eq!(rejected.status.code(), Some(1), "{}", stderr(&rejected));
    assert!(
        stderr(&rejected).contains("must be a single line"),
        "{}",
        stderr(&rejected)
    );
    assert_eq!(fs::read(&path).expect("read bytes"), before);

    let accepted = run(
        &project,
        &["task", "edit", "1", "--dod", "new dod item"],
    );
    assert!(accepted.status.success(), "{}", stderr(&accepted));
    let task = read_task(&path);
    let dod: Vec<(u32, String, bool)> = task
        .definition_of_done_items
        .iter()
        .map(|item| (item.index, item.text.clone(), item.checked))
        .collect();
    assert_eq!(
        dod,
        vec![
            (1, "tests".to_string(), false),
            (2, "new dod item".to_string(), false),
        ]
    );
    let raw = fs::read_to_string(&path).expect("read");
    assert!(!raw.contains("line one"), "{raw}");
    assert!(!raw.contains("line two"), "{raw}");
}
