//! Milestone file management and due-date handling: lifecycle
//! commands manage files, due dates and linked tasks, and due
//! dates normalize or are rejected when invalid.

use super::*;

#[test]
fn milestone_lifecycle_manages_files_due_dates_and_tasks() {
    let project = unique_project("milestones", config_english());
    seed_graph(&project);

    let list = run(&project, &["milestone", "list", "--plain"]);
    assert!(list.status.success(), "stderr: {}", stderr(&list));
    let listing = stdout(&list);
    assert!(
        listing.contains("m-0: Release One (0/6 done, due 2026-06-30)"),
        "{listing}"
    );
    assert!(listing.contains("m-1: Release Two (2/5 done)"), "{listing}");
    assert!(listing.contains("Active milestones (2):"), "{listing}");

    let alias = run(&project, &["milestones", "list", "--plain"]);
    assert_eq!(stdout(&alias), listing);

    let added = run(
        &project,
        &[
            "milestone",
            "add",
            "Release Three",
            "--description",
            "Third release scope",
            "--due-date",
            "2026-09-30",
        ],
    );
    assert!(added.status.success(), "stderr: {}", stderr(&added));
    assert!(
        stdout(&added).contains("Created milestone \"Release Three\" (m-3)."),
        "{}",
        stdout(&added)
    );
    let milestone_path = project.join("backlog/milestones/m-3 - release-three.md");
    assert!(milestone_path.is_file());
    let content = fs::read_to_string(&milestone_path).expect("milestone file");
    assert!(content.contains("id: m-3"), "{content}");
    assert!(content.contains("title: \"Release Three\""), "{content}");
    assert!(content.contains("due_date: \"2026-09-30\""), "{content}");
    assert!(content.contains("Third release scope"), "{content}");

    let conflict = run(&project, &["milestone", "add", "release three"]);
    assert_eq!(conflict.status.code(), Some(1));
    assert!(
        stderr(&conflict).contains("Milestone alias conflict: \"release three\" matches existing milestone \"Release Three\" (m-3)."),
        "{}",
        stderr(&conflict)
    );

    let invalid_due = run(
        &project,
        &["milestone", "add", "Bad Due", "--due-date", "2026-13-01"],
    );
    assert_eq!(invalid_due.status.code(), Some(1));
    assert!(
        stderr(&invalid_due).contains("Due date must be a date in YYYY-MM-DD format"),
        "{}",
        stderr(&invalid_due)
    );

    let created = run(
        &project,
        &[
            "task",
            "create",
            "Milestone Task",
            "--milestone",
            "Release Three",
            "--description",
            "Created",
        ],
    );
    assert!(created.status.success(), "stderr: {}", stderr(&created));
    assert!(
        stdout(&created).contains("Created task TASK-19"),
        "{}",
        stdout(&created)
    );
    let task_text = fs::read_to_string(project.join("backlog/tasks/task-19 - Milestone-Task.md"))
        .expect("task file");
    assert!(task_text.contains("milestone: m-3"), "{task_text}");

    let unknown = run(
        &project,
        &["task", "edit", "TASK-2", "--milestone", "Unknown Milestone"],
    );
    assert!(unknown.status.success(), "stderr: {}", stderr(&unknown));
    let unknown_task = fs::read_to_string(project.join("backlog/tasks/task-2 - Second Child.md"))
        .expect("task file");
    assert!(
        unknown_task.contains("milestone: Unknown Milestone"),
        "{unknown_task}"
    );

    let exact = run(
        &project,
        &["task", "edit", "TASK-1", "--milestone", "Release Three"],
    );
    assert!(exact.status.success(), "stderr: {}", stderr(&exact));
    let resolved_task = fs::read_to_string(project.join("backlog/tasks/task-1 - Parent Epic.md"))
        .expect("task file");
    assert!(resolved_task.contains("milestone: m-3"), "{resolved_task}");

    let renamed = run(
        &project,
        &[
            "milestone",
            "rename",
            "Release Three",
            "Release Prime",
            "--due-date",
            "2026-10-15",
        ],
    );
    assert!(renamed.status.success(), "stderr: {}", stderr(&renamed));
    let renamed_text = stdout(&renamed);
    assert!(
        renamed_text
            .contains("Renamed milestone \"Release Three\" (m-3) → \"Release Prime\" (m-3)."),
        "{renamed_text}"
    );
    assert!(
        renamed_text.contains("Updated 2 local tasks: TASK-1, TASK-19"),
        "{renamed_text}"
    );
    assert!(project
        .join("backlog/milestones/m-3 - release-prime.md")
        .is_file());
    assert!(!project
        .join("backlog/milestones/m-3 - release-three.md")
        .exists());

    let cleared = run(
        &project,
        &[
            "milestone",
            "rename",
            "Release Prime",
            "Release Final",
            "--clear-due-date",
            "--no-update-tasks",
        ],
    );
    assert!(cleared.status.success(), "stderr: {}", stderr(&cleared));
    let cleared_text = stdout(&cleared);
    assert!(
        cleared_text.contains("Cleared milestone due date."),
        "{cleared_text}"
    );
    assert!(
        cleared_text.contains("Skipped updating tasks (updateTasks=false)."),
        "{cleared_text}"
    );
    let final_file = fs::read_to_string(project.join("backlog/milestones/m-3 - release-final.md"))
        .expect("renamed file");
    assert!(!final_file.contains("due_date:"), "{final_file}");

    let conflict_due = run(
        &project,
        &[
            "milestone",
            "rename",
            "Release Final",
            "Other",
            "--due-date",
            "2026-10-15",
            "--clear-due-date",
        ],
    );
    assert_eq!(conflict_due.status.code(), Some(1));
    assert!(
        stderr(&conflict_due).contains("Cannot use --due-date and --clear-due-date together."),
        "{}",
        stderr(&conflict_due)
    );

    let removed = run(&project, &["milestone", "remove", "Release Final"]);
    assert!(removed.status.success(), "stderr: {}", stderr(&removed));
    let removed_text = stdout(&removed);
    assert!(
        removed_text.contains("Removed milestone \"Release Final\" (m-3)."),
        "{removed_text}"
    );
    assert!(
        removed_text.contains("Cleared milestone for 2 local tasks: TASK-1, TASK-19"),
        "{removed_text}"
    );
    assert!(project
        .join("backlog/archive/milestones/m-3 - release-final.md")
        .is_file());
    let cleared_task =
        fs::read_to_string(project.join("backlog/tasks/task-19 - Milestone-Task.md"))
            .expect("task file");
    assert!(!cleared_task.contains("milestone:"), "{cleared_task}");

    let keep_add = run(&project, &["milestone", "add", "Keep Me"]);
    assert!(keep_add.status.success(), "stderr: {}", stderr(&keep_add));
    let keep_edit = run(
        &project,
        &["task", "edit", "TASK-3", "--milestone", "Keep Me"],
    );
    assert!(keep_edit.status.success(), "stderr: {}", stderr(&keep_edit));
    let keep_remove = run(
        &project,
        &["milestone", "remove", "Keep Me", "--task-handling", "keep"],
    );
    assert!(
        keep_remove.status.success(),
        "stderr: {}",
        stderr(&keep_remove)
    );
    assert!(
        stdout(&keep_remove).contains("Kept task milestone values unchanged"),
        "{}",
        stdout(&keep_remove)
    );
    let kept_task = fs::read_to_string(project.join("backlog/tasks/task-3 - First Child.md"))
        .expect("task file");
    assert!(kept_task.contains("milestone: m-4"), "{kept_task}");

    let target = run(&project, &["milestone", "add", "Reassign Target"]);
    assert!(target.status.success(), "stderr: {}", stderr(&target));
    let source = run(&project, &["milestone", "add", "Reassign Source"]);
    assert!(source.status.success(), "stderr: {}", stderr(&source));
    let source_edit = run(
        &project,
        &["task", "edit", "TASK-3", "--milestone", "Reassign Source"],
    );
    assert!(
        source_edit.status.success(),
        "stderr: {}",
        stderr(&source_edit)
    );
    let moved = run(
        &project,
        &[
            "milestone",
            "remove",
            "Reassign Source",
            "--task-handling",
            "reassign",
            "--reassign-to",
            "Reassign Target",
        ],
    );
    assert!(moved.status.success(), "stderr: {}", stderr(&moved));
    let moved_text = stdout(&moved);
    assert!(
        moved_text.contains("Reassigned 1 local task to \"Reassign Target\" (m-5): TASK-3"),
        "{moved_text}"
    );
    let reassigned_task = fs::read_to_string(project.join("backlog/tasks/task-3 - First Child.md"))
        .expect("task file");
    assert!(
        reassigned_task.contains("milestone: m-5"),
        "{reassigned_task}"
    );

    let invalid_mode = run(
        &project,
        &[
            "milestone",
            "remove",
            "Reassign Target",
            "--task-handling",
            "punt",
        ],
    );
    assert_eq!(invalid_mode.status.code(), Some(1));
    assert!(
        stderr(&invalid_mode)
            .contains("Invalid task handling: punt. Valid values are: clear, keep, reassign"),
        "{}",
        stderr(&invalid_mode)
    );
    let missing_target = run(
        &project,
        &[
            "milestone",
            "remove",
            "Reassign Target",
            "--task-handling",
            "reassign",
        ],
    );
    assert_eq!(missing_target.status.code(), Some(1));
    assert!(
        stderr(&missing_target).contains("reassignTo is required when taskHandling is reassign.")
    );
    let ghost_target = run(
        &project,
        &[
            "milestone",
            "remove",
            "Reassign Target",
            "--task-handling",
            "reassign",
            "--reassign-to",
            "Ghost",
        ],
    );
    assert_eq!(ghost_target.status.code(), Some(1));
    assert!(
        stderr(&ghost_target).contains("Target milestone not found: \"Ghost\""),
        "{}",
        stderr(&ghost_target)
    );
    let same_target = run(
        &project,
        &[
            "milestone",
            "remove",
            "Reassign Target",
            "--task-handling",
            "reassign",
            "--reassign-to",
            "Reassign Target",
        ],
    );
    assert_eq!(same_target.status.code(), Some(1));
    assert!(
        stderr(&same_target).contains("reassignTo must be different from the removed milestone.")
    );

    let archived = run(&project, &["milestone", "archive", "Reassign Target"]);
    assert!(archived.status.success(), "stderr: {}", stderr(&archived));
    assert!(
        stdout(&archived).contains("Archived milestone \"Reassign Target\" (m-5)."),
        "{}",
        stdout(&archived)
    );
    assert!(project
        .join("backlog/archive/milestones/m-5 - reassign-target.md")
        .is_file());
    let missing = run(&project, &["milestone", "archive", "Ghost"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        stderr(&missing).contains("Milestone not found: \"Ghost\""),
        "{}",
        stderr(&missing)
    );

    let config_get = run(&project, &["config", "get", "milestones"]);
    assert!(
        config_get.status.success(),
        "stderr: {}",
        stderr(&config_get)
    );
    assert!(stdout(&config_get).contains("m-0"));
    let config_set = run(&project, &["config", "set", "milestones", "m-9"]);
    assert_eq!(config_set.status.code(), Some(1));
    assert!(
        stderr(&config_set).contains("milestones cannot be set directly."),
        "{}",
        stderr(&config_set)
    );

    let unknown_command = run(&project, &["milestone", "bogus"]);
    assert_eq!(unknown_command.status.code(), Some(1));
    assert!(
        stderr(&unknown_command).contains(
            "error: unknown command 'bogus'\nRun with --help to see accepted fields and examples."
        ),
        "{}",
        stderr(&unknown_command)
    );
}

#[test]
fn due_dates_normalize_and_reject_invalid_values() {
    let project = unique_project("due-dates", config_english());
    seed_graph(&project);

    let set = run(
        &project,
        &[
            "task",
            "edit",
            "TASK-1",
            "--due-date",
            "2026-08-10T12:30:00Z",
        ],
    );
    assert!(set.status.success(), "stderr: {}", stderr(&set));
    let task = fs::read_to_string(project.join("backlog/tasks/task-1 - Parent Epic.md"))
        .expect("task file");
    assert!(
        task.contains("due_date: '2026-08-10'") || task.contains("due_date: 2026-08-10"),
        "{task}"
    );

    let invalid = run(
        &project,
        &["task", "edit", "TASK-1", "--due-date", "2026-02-30"],
    );
    assert_eq!(invalid.status.code(), Some(1));
    assert!(
        stderr(&invalid)
            .contains("Due date must be a date in YYYY-MM-DD format (for example, 2026-08-10)."),
        "{}",
        stderr(&invalid)
    );
    let conflict = run(
        &project,
        &[
            "task",
            "edit",
            "TASK-1",
            "--due-date",
            "2026-08-10",
            "--clear-due-date",
        ],
    );
    assert_eq!(conflict.status.code(), Some(1));
    assert!(
        stderr(&conflict).contains("Cannot use --due-date and --clear-due-date together."),
        "{}",
        stderr(&conflict)
    );

    let cleared = run(&project, &["task", "edit", "TASK-1", "--clear-due-date"]);
    assert!(cleared.status.success(), "stderr: {}", stderr(&cleared));
    let task = fs::read_to_string(project.join("backlog/tasks/task-1 - Parent Epic.md"))
        .expect("task file");
    assert!(!task.contains("due_date:"), "{task}");
}
