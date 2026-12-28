use super::assignment::{apply_removal_task_policy, local_active_tasks};
use super::*;
use crate::locks::LockError;
use crate::mutate::MutationError;
use crate::project::ProjectContext;
use std::fs;
use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Milestone Fencing\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n";
const MILESTONE: &str =
    "---\nid: m-0\ntitle: \"Release Uno\"\n---\n\n## Description\n\nMilestone: Release Uno\n";

fn temp_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-milestones-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    root
}

fn rename_options() -> RenameMilestoneOptions {
    RenameMilestoneOptions {
        update_tasks: true,
        due_date: DueDateChange::Keep,
    }
}

#[test]
fn rename_milestone_fails_closed_when_the_identity_lock_is_held() {
    let root = temp_project("lock-held");
    let path = root.join("backlog/milestones/m-0 - release-uno.md");
    fs::write(&path, MILESTONE).expect("write milestone");
    let before = fs::read(&path).expect("read milestone");
    let project = ProjectContext::open(&root).expect("open project");
    let lock =
        crate::locks::content_record_lock_path(&project.backlog_path, MILESTONE_LOCK_SCOPE, "m-0");
    fs::create_dir_all(&lock).expect("hold the identity lock");
    let error = rename_milestone(&project, "Release Uno", "Release Dos", &rename_options())
        .expect_err("a held identity lock must block the rename");
    assert!(
        matches!(&error, MilestoneError::Validation(message) if message.contains("being modified by another process")),
        "unexpected error: {error:?}"
    );
    assert_eq!(
        fs::read(&path).expect("read milestone"),
        before,
        "the milestone file must stay untouched"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn milestone_identity_lock_is_released_after_a_rename() {
    let root = temp_project("lock-released");
    let path = root.join("backlog/milestones/m-0 - release-uno.md");
    fs::write(&path, MILESTONE).expect("write milestone");
    let project = ProjectContext::open(&root).expect("open project");
    rename_milestone(&project, "Release Uno", "Release Dos", &rename_options())
        .expect("rename milestone");
    let locks = project.backlog_path.join(".locks");
    let held: Vec<String> = fs::read_dir(&locks)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.starts_with("milestone-"))
                .collect()
        })
        .unwrap_or_default();
    assert!(
        held.is_empty(),
        "the identity lock must be released: {held:?}"
    );
    let _ = fs::remove_dir_all(&root);
}

fn write_task(root: &Path, id: &str, title: &str) {
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\npriority: medium\nordinal: 1\nmilestone: m-0\n---\n\n## Description\n\n{title} body.\n"
    );
    fs::write(
        root.join(format!("backlog/tasks/{id} - {title}.md")),
        content,
    )
    .expect("write task");
}

#[test]
fn removal_task_policy_rolls_back_the_edited_tasks_when_the_lock_is_lost() {
    let root = temp_project("lock-lost");
    fs::create_dir_all(root.join("backlog/archive/tasks")).expect("create archive dir");
    write_task(&root, "TASK-1", "First");
    write_task(&root, "TASK-2", "Second");
    let project = ProjectContext::open(&root).expect("open project");
    let matches: Vec<crate::task::Task> = local_active_tasks(&project)
        .expect("load tasks")
        .into_iter()
        .filter(|task| task.milestone.as_deref() == Some("m-0"))
        .collect();
    assert_eq!(matches.len(), 2, "both tasks must reference the milestone");

    // The identity lock is reported as lost right before the second task
    // is edited, after the first one was already updated.
    let checks = std::cell::Cell::new(0usize);
    let verify_owner = || {
        checks.set(checks.get() + 1);
        if checks.get() == 2 {
            Err(MutationError::Lock(LockError::TaskContended {
                task_id: "m-0".to_string(),
            }))
        } else {
            Ok(())
        }
    };
    let error = apply_removal_task_policy(
        &project,
        "Release Uno",
        &matches,
        TaskHandling::Clear,
        None,
        &verify_owner,
    )
    .expect_err("a lost identity lock must abort the removal");
    assert!(
        matches!(&error, MilestoneError::Validation(message) if message.contains("being modified by another process")),
        "unexpected error: {error:?}"
    );
    let first =
        fs::read_to_string(root.join("backlog/tasks/TASK-1 - First.md")).expect("read first task");
    assert!(
        first.contains("milestone: m-0"),
        "the first task must keep its milestone: {first}"
    );
    let second = fs::read_to_string(root.join("backlog/tasks/TASK-2 - Second.md"))
        .expect("read second task");
    assert!(
        second.contains("milestone: m-0"),
        "the second task must keep its milestone: {second}"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn removal_task_policy_edits_no_task_when_the_lock_is_already_lost() {
    let root = temp_project("lock-lost-up-front");
    fs::create_dir_all(root.join("backlog/archive/tasks")).expect("create archive dir");
    write_task(&root, "TASK-1", "First");
    write_task(&root, "TASK-2", "Second");
    let project = ProjectContext::open(&root).expect("open project");
    let matches: Vec<crate::task::Task> = local_active_tasks(&project)
        .expect("load tasks")
        .into_iter()
        .filter(|task| task.milestone.as_deref() == Some("m-0"))
        .collect();
    assert_eq!(matches.len(), 2, "both tasks must reference the milestone");

    let verify_owner = || {
        Err(MutationError::Lock(LockError::TaskContended {
            task_id: "m-0".to_string(),
        }))
    };
    let error = apply_removal_task_policy(
        &project,
        "Release Uno",
        &matches,
        TaskHandling::Clear,
        None,
        &verify_owner,
    )
    .expect_err("a lost identity lock must abort the removal");
    assert!(
        matches!(&error, MilestoneError::Validation(message) if message.contains("being modified by another process")),
        "unexpected error: {error:?}"
    );
    for (id, title) in [("TASK-1", "First"), ("TASK-2", "Second")] {
        let content = fs::read_to_string(root.join(format!("backlog/tasks/{id} - {title}.md")))
            .expect("read task");
        assert!(
            content.contains("milestone: m-0"),
            "{id} must not be edited: {content}"
        );
    }
    let _ = fs::remove_dir_all(&root);
}
