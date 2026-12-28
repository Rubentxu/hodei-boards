//! HDB-169 (S26) characterization of the milestone surface (`milestones`):
//! the invalid-due-date journey and the removal-with-reassignment journey
//! through the public API. This file pins, before `milestones.rs` is split
//! into private submodules (parse, dates, assignment, lifecycle), the exact
//! validation error for an unusable due date on add and rename (with no
//! filesystem effect), the stored-date interpretation on listing (an
//! invalid stored date hides the record, an empty one reads as no date),
//! and the removal outcome with task reassignment (outcome fields, task
//! files, and the archive move). The refactor must keep every assertion
//! here green unchanged.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::milestones::{
    add_milestone, archive_milestone, list_active_milestones, list_archived_milestones,
    remove_milestone, rename_milestone, DueDateChange, MilestoneError, RenameMilestoneOptions,
    TaskHandling,
};
use hodei_boards_backlog::project::ProjectContext;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const DUE_DATE_ERROR: &str =
    "Due date must be a date in YYYY-MM-DD format (for example, 2026-08-10).";

fn unique_root(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-milestones-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for directory in [
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/tasks",
        "backlog/archive/tasks",
    ] {
        fs::create_dir_all(root.join(directory)).expect("create fixture directory");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"Milestone Journey\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &std::path::Path, id: &str, title: &str, milestone: Option<&str>) {
    let milestone_line =
        milestone.map_or_else(String::new, |value| format!("milestone: {value}\n"));
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\npriority: medium\nordinal: 1\n{milestone_line}---\n\n## Description\n\n{title} body.\n"
    );
    fs::write(
        root.join(format!("backlog/tasks/{id} - {title}.md")),
        content,
    )
    .expect("write task");
}

fn task_milestone_line(root: &std::path::Path, id: &str, title: &str) -> Option<String> {
    let content = fs::read_to_string(root.join(format!("backlog/tasks/{id} - {title}.md")))
        .expect("read task");
    content
        .lines()
        .find(|line| line.starts_with("milestone:"))
        .map(str::to_string)
}

fn rename_options(due_date: DueDateChange) -> RenameMilestoneOptions {
    RenameMilestoneOptions {
        update_tasks: true,
        due_date,
    }
}

#[test]
fn invalid_due_date_is_rejected_on_add_and_rename_without_effects() {
    let root = unique_root("invalid-date");
    let project = ProjectContext::open(&root).expect("open project");

    // Add: an unusable calendar day is the exact validation message and
    // leaves no milestone behind.
    let error = add_milestone(&project, "Release Uno", None, Some("2026-02-30"))
        .expect_err("an invalid due date must fail the add");
    assert_eq!(
        error,
        MilestoneError::Validation(DUE_DATE_ERROR.to_string())
    );
    assert!(
        list_active_milestones(&project).is_empty(),
        "the rejected add must create no milestone"
    );

    // Add: a timestamp-shaped value keeps only its calendar day.
    let created = add_milestone(
        &project,
        "Release Uno",
        Some("First release"),
        Some("2026-08-10T09:30:00Z"),
    )
    .expect("add milestone with a timestamp-shaped due date");
    assert_eq!(created.due_date.as_deref(), Some("2026-08-10"));
    assert_eq!(created.description, "First release");
    let created_path = created.file_path.clone();
    let created_bytes = fs::read(&created_path).expect("read created milestone");

    // Rename: setting an invalid due date fails the same way and leaves
    // the record byte-identical.
    let error = rename_milestone(
        &project,
        "Release Uno",
        "Release Uno",
        &rename_options(DueDateChange::Set("10/08/2026".to_string())),
    )
    .expect_err("an invalid due date must fail the rename");
    assert_eq!(
        error,
        MilestoneError::Validation(DUE_DATE_ERROR.to_string())
    );
    assert_eq!(
        fs::read(&created_path).expect("read milestone after failed rename"),
        created_bytes,
        "the failed rename must not touch the milestone file"
    );

    // Rename: a valid set applies, then an explicit clear removes it.
    let renamed = rename_milestone(
        &project,
        "Release Uno",
        "Release Uno",
        &rename_options(DueDateChange::Set("2026-09-01".to_string())),
    )
    .expect("rename with a valid due date");
    assert!(renamed.due_date_changed);
    assert_eq!(renamed.due_date.as_deref(), Some("2026-09-01"));
    let cleared = rename_milestone(
        &project,
        "Release Uno",
        "Release Uno",
        &rename_options(DueDateChange::Clear),
    )
    .expect("rename clearing the due date");
    assert!(cleared.due_date_changed);
    assert_eq!(cleared.due_date, None);

    let listed = list_active_milestones(&project);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, created.id);
    assert_eq!(listed[0].due_date, None);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_stored_invalid_due_date_hides_the_record_an_empty_one_reads_as_none() {
    let root = unique_root("stored-date");
    fs::write(
        root.join("backlog/milestones/m-0 - broken.md"),
        "---\nid: m-0\ntitle: \"Broken\"\ndue_date: \"2026-13-01\"\n---\n\n## Description\n\nBroken body.\n",
    )
    .expect("write milestone with an invalid stored date");
    fs::write(
        root.join("backlog/milestones/m-1 - dateless.md"),
        "---\nid: m-1\ntitle: \"Dateless\"\ndue_date: \"\"\n---\n\n## Description\n\nDateless body.\n",
    )
    .expect("write milestone with an empty stored date");
    fs::write(
        root.join("backlog/milestones/m-2 - dated.md"),
        "---\nid: m-2\ntitle: \"Dated\"\ndue_date: \"2026-08-10\"\n---\n\n## Description\n\nDated body.\n",
    )
    .expect("write milestone with a stored date");

    let project = ProjectContext::open(&root).expect("open project");
    let listed = list_active_milestones(&project);
    let ids: Vec<&str> = listed
        .iter()
        .map(|milestone| milestone.id.as_str())
        .collect();
    assert_eq!(
        ids,
        ["m-1", "m-2"],
        "the record with an invalid stored due date must be skipped"
    );
    assert_eq!(
        listed[0].due_date, None,
        "an empty stored date reads as none"
    );
    assert_eq!(listed[1].due_date.as_deref(), Some("2026-08-10"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn removal_with_reassignment_moves_tasks_and_archives_the_record() {
    let root = unique_root("reassign");
    let project = ProjectContext::open(&root).expect("open project");
    let source = add_milestone(&project, "Release Uno", None, None).expect("add source");
    let target = add_milestone(&project, "Release Dos", None, None).expect("add target");
    assert_eq!(source.id, "m-0");
    assert_eq!(target.id, "m-1");
    write_task(&root, "TASK-1", "First", Some("m-0"));
    write_task(&root, "TASK-2", "Second", Some("m-1"));
    write_task(&root, "TASK-3", "Third", None);
    let source_path = source.file_path.clone();
    let source_bytes = fs::read(&source_path).expect("read source milestone");

    // Removing without a reassign target (or onto itself, or to a missing
    // milestone) fails before any task or file changes.
    let error = remove_milestone(&project, "Release Uno", TaskHandling::Reassign, None)
        .expect_err("reassign without a target must fail");
    assert_eq!(
        error,
        MilestoneError::Validation(
            "reassignTo is required when taskHandling is reassign.".to_string()
        )
    );
    let error = remove_milestone(
        &project,
        "Release Uno",
        TaskHandling::Reassign,
        Some("Release Uno"),
    )
    .expect_err("reassigning onto the removed milestone must fail");
    assert_eq!(
        error,
        MilestoneError::Validation(
            "reassignTo must be different from the removed milestone.".to_string()
        )
    );
    let error = remove_milestone(
        &project,
        "Release Uno",
        TaskHandling::Reassign,
        Some("No Such Milestone"),
    )
    .expect_err("reassigning to a missing milestone must fail");
    assert_eq!(
        error,
        MilestoneError::Validation("Target milestone not found: \"No Such Milestone\"".to_string())
    );
    assert_eq!(
        task_milestone_line(&root, "TASK-1", "First").as_deref(),
        Some("milestone: m-0"),
        "the rejected removals must not edit tasks"
    );
    assert!(
        source_path.exists(),
        "the rejected removals must keep the record"
    );

    let outcome = remove_milestone(
        &project,
        "Release Uno",
        TaskHandling::Reassign,
        Some("Release Dos"),
    )
    .expect("remove with reassignment");
    assert_eq!(outcome.title, "Release Uno");
    assert_eq!(outcome.id, "m-0");
    assert_eq!(outcome.handling, TaskHandling::Reassign);
    assert_eq!(outcome.reassign_title.as_deref(), Some("Release Dos"));
    assert_eq!(outcome.reassign_id.as_deref(), Some("m-1"));
    assert_eq!(outcome.updated_task_ids, ["TASK-1"]);

    assert_eq!(
        task_milestone_line(&root, "TASK-1", "First").as_deref(),
        Some("milestone: m-1"),
        "the matching task must point at the target milestone"
    );
    assert_eq!(
        task_milestone_line(&root, "TASK-2", "Second").as_deref(),
        Some("milestone: m-1"),
        "tasks already on the target stay untouched"
    );
    assert_eq!(
        task_milestone_line(&root, "TASK-3", "Third"),
        None,
        "tasks without a milestone stay untouched"
    );

    let active_ids: Vec<String> = list_active_milestones(&project)
        .into_iter()
        .map(|milestone| milestone.id)
        .collect();
    assert_eq!(active_ids, ["m-1"]);
    let archived = list_archived_milestones(&project);
    assert_eq!(archived.len(), 1);
    assert_eq!(archived[0].id, "m-0");
    assert!(!source_path.exists(), "the active record must move away");
    assert_eq!(
        fs::read(&archived[0].file_path).expect("read archived milestone"),
        source_bytes,
        "archiving must preserve the record bytes"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn removal_of_an_archived_record_with_reassignment_deletes_it() {
    let root = unique_root("reassign-archived");
    let project = ProjectContext::open(&root).expect("open project");
    add_milestone(&project, "Release Uno", None, None).expect("add source");
    add_milestone(&project, "Release Dos", None, None).expect("add target");
    write_task(&root, "TASK-1", "First", Some("m-0"));
    archive_milestone(&project, "Release Uno").expect("archive source");

    let outcome = remove_milestone(
        &project,
        "Release Uno",
        TaskHandling::Reassign,
        Some("Release Dos"),
    )
    .expect("remove the archived record with reassignment");
    assert_eq!(outcome.id, "m-0");
    assert_eq!(outcome.reassign_id.as_deref(), Some("m-1"));
    assert_eq!(outcome.updated_task_ids, ["TASK-1"]);
    assert_eq!(
        task_milestone_line(&root, "TASK-1", "First").as_deref(),
        Some("milestone: m-1")
    );
    assert!(
        list_archived_milestones(&project).is_empty(),
        "an archived record is deleted permanently on removal"
    );
    assert_eq!(
        list_active_milestones(&project)
            .iter()
            .map(|milestone| milestone.id.as_str())
            .collect::<Vec<_>>(),
        ["m-1"]
    );
    let _ = fs::remove_dir_all(&root);
}
