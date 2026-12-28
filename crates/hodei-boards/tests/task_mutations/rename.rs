//! Tests for editing through symlinks and for title renames that must
//! preserve or restore the task path.

use super::*;

#[test]
fn edit_follows_task_symlink_and_preserves_the_link() {
    use std::os::unix::fs::symlink;

    let project = unique_project("symlink");
    fs::create_dir_all(project.join("storage")).expect("create storage dir");
    let real = project.join("storage/task-1.md");
    fs::write(&real, TASK_BASE).expect("write target task");
    let link = project.join("backlog/tasks/task-1 - Original.md");
    symlink("../../storage/task-1.md", &link).expect("create task symlink");

    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(
        fs::symlink_metadata(&link)
            .expect("link meta")
            .file_type()
            .is_symlink(),
        "task path must stay a symlink"
    );
    assert_eq!(
        fs::read_link(&link).expect("link target"),
        PathBuf::from("../../storage/task-1.md")
    );
    let target = fs::read_to_string(&real).expect("read target");
    assert!(target.contains("status: In Progress"), "{target}");

    let renamed = run(&project, &["task", "edit", "1", "--title", "Renamed Title"]);
    assert!(renamed.status.success(), "stderr: {}", stderr(&renamed));
    let new_link = project.join("backlog/tasks/task-1 - Renamed-Title.md");
    assert!(
        fs::symlink_metadata(&new_link)
            .expect("renamed link meta")
            .file_type()
            .is_symlink(),
        "renamed task path must stay a symlink"
    );
    assert_eq!(
        fs::read_link(&new_link).expect("renamed link target"),
        PathBuf::from("../../storage/task-1.md")
    );
    assert!(fs::symlink_metadata(&link).is_err(), "old link is renamed");
    let target = fs::read_to_string(&real).expect("read target after rename");
    assert!(target.contains("title: Renamed Title"), "{target}");
    let _ = fs::remove_dir_all(project);
}

#[test]
fn symlink_title_rename_failure_restores_link() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let project = unique_project("symlink-fail");
    let storage = project.join("storage");
    fs::create_dir_all(&storage).expect("create storage dir");
    let real = storage.join("task-1.md");
    fs::write(&real, TASK_BASE).expect("write target task");
    let link = project.join("backlog/tasks/task-1 - Original.md");
    symlink("../../storage/task-1.md", &link).expect("create task symlink");
    let target_before = fs::read(&real).expect("read target");

    let mut permissions = fs::metadata(&storage).expect("stat storage").permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&storage, permissions).expect("lock storage dir");

    let output = run(&project, &["task", "edit", "1", "--title", "Renamed Title"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "edit should fail: {output:?}"
    );
    assert!(
        fs::symlink_metadata(&link)
            .expect("link meta")
            .file_type()
            .is_symlink(),
        "failed rename must restore the original link path"
    );
    assert_eq!(
        fs::read_link(&link).expect("link target"),
        PathBuf::from("../../storage/task-1.md")
    );
    assert!(
        fs::symlink_metadata(project.join("backlog/tasks/task-1 - Renamed-Title.md")).is_err(),
        "failed rename must not leave the renamed link behind"
    );
    assert_eq!(fs::read(&real).expect("target unchanged"), target_before);

    let mut restore = fs::metadata(&storage).expect("stat storage").permissions();
    restore.set_mode(0o755);
    fs::set_permissions(&storage, restore).expect("restore storage dir");
    let _ = fs::remove_dir_all(project);
}

#[test]
fn title_rename_collision_with_existing_path_leaves_both_untouched() {
    let project = unique_project("title-collision");
    let original = write_task(&project, "task-1 - Original.md", TASK_BASE);
    let before = fs::read(&original).expect("read original task");
    let blocker = project.join("backlog/tasks/task-1 - Renamed-Title.md");
    fs::write(&blocker, "occupied by another writer").expect("write blocker");
    let blocker_before = fs::read(&blocker).expect("read blocker");
    let output = run(&project, &["task", "edit", "1", "--title", "Renamed Title"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains("another file already exists at that path"),
        "{error}"
    );
    assert_eq!(fs::read(&original).expect("original unchanged"), before);
    assert_eq!(
        fs::read(&blocker).expect("blocker unchanged"),
        blocker_before
    );
    let _ = fs::remove_dir_all(project);
}
