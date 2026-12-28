//! Tests for task identity resolution: zero-padded and dotted ids,
//! ambiguous matches and unparseable duplicates.

use super::*;

#[test]
fn unparseable_duplicate_fails_closed() {
    let project = unique_project("unparseable");
    let valid = write_task(
        &project,
        "task-1 - A.md",
        &TASK_BASE.replace("title: Original", "title: A"),
    );
    let broken = write_task(
        &project,
        "task-001 - B.md",
        &TASK_BASE
            .replace("id: TASK-1", "id: TASK-001")
            .replace("title: Original", "title: B")
            .replace("dependencies: []", "dependencies: not-a-list"),
    );
    let valid_before = fs::read(&valid).expect("read valid");
    let broken_before = fs::read(&broken).expect("read broken");

    let output = run(&project, &["task", "edit", "1", "--status", "Done"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(!stderr(&output).is_empty());
    assert_eq!(fs::read(&valid).expect("valid unchanged"), valid_before);
    assert_eq!(fs::read(&broken).expect("broken unchanged"), broken_before);
    let _ = fs::remove_dir_all(project);
}

#[test]
fn zero_padded_ids_prefixes_and_dotted_routes_resolve() {
    let project = unique_project("padded");
    let config = CONFIG.replace(
        "task_prefix: \"task\"\n",
        "task_prefix: \"BACK\"\nzero_padded_ids: 3\n",
    );
    fs::write(project.join("backlog/config.yml"), config).expect("write config");

    let created = run(&project, &["task", "create", "First"]);
    assert!(created.status.success(), "stderr: {}", stderr(&created));
    assert!(stdout(&created).contains("Created task BACK-001"));

    let child = run(&project, &["task", "create", "Child", "--parent", "1"]);
    assert!(child.status.success(), "stderr: {}", stderr(&child));
    assert!(stdout(&child).contains("Created task BACK-001.01"));

    let child_plain = run(
        &project,
        &["task", "create", "PlainChild", "--parent", "1", "--plain"],
    );
    assert!(
        child_plain.status.success(),
        "stderr: {}",
        stderr(&child_plain)
    );
    let plain = stdout(&child_plain);
    assert!(plain.contains("Parent: BACK-001\n"), "plain: {plain}");
    assert!(
        !plain.contains("Parent: BACK-001 - First"),
        "create plain must not attach parent title: {plain}"
    );

    let view_numeric = run(&project, &["task", "view", "001.01", "--plain"]);
    assert!(
        view_numeric.status.success(),
        "stderr: {}",
        stderr(&view_numeric)
    );
    let view_text = stdout(&view_numeric);
    assert!(
        view_text.contains("Task BACK-001.01 - Child"),
        "{view_text}"
    );
    assert!(
        view_text.contains("Parent: BACK-001 - First"),
        "{view_text}"
    );

    let view_prefix = run(&project, &["task", "view", "back-001", "--plain"]);
    assert!(
        view_prefix.status.success(),
        "stderr: {}",
        stderr(&view_prefix)
    );
    assert!(stdout(&view_prefix).contains("Task BACK-001 - First"));

    let edit = run(
        &project,
        &[
            "task",
            "edit",
            "1.1",
            "--assignee",
            "@bob",
            "--add-label",
            "alpha",
        ],
    );
    assert!(edit.status.success(), "stderr: {}", stderr(&edit));
    assert!(stdout(&edit).contains("Updated task BACK-001.01"));

    let edit_case = run(
        &project,
        &["task", "edit", "back-001.01", "--add-label", "beta"],
    );
    assert!(edit_case.status.success(), "stderr: {}", stderr(&edit_case));

    let child_path = project.join("backlog/tasks/back-001.01 - Child.md");
    let child_text = fs::read_to_string(&child_path).expect("read child");
    let parsed = parse_task(&child_text, Some(&child_path)).expect("parse child");
    assert_eq!(parsed.id, "BACK-001.01");
    assert!(parsed.assignee.iter().any(|value| value == "@bob"));
    assert!(parsed.labels.iter().any(|value| value == "alpha"));
    assert!(parsed.labels.iter().any(|value| value == "beta"));
    let _ = fs::remove_dir_all(project);
}

#[test]
fn ambiguous_identity_fails_closed_without_touching_files() {
    let project = unique_project("ambiguous");
    let first = write_task(
        &project,
        "task-1 - A.md",
        &TASK_BASE.replace("title: Original", "title: A"),
    );
    let second = write_task(
        &project,
        "task-001 - B.md",
        &TASK_BASE
            .replace("id: TASK-1", "id: TASK-001")
            .replace("title: Original", "title: B"),
    );
    let first_bytes = fs::read(&first).expect("read first");
    let second_bytes = fs::read(&second).expect("read second");
    let before_files = collect_files(&project);

    let edit = run(&project, &["task", "edit", "1", "--status", "Done"]);
    assert_eq!(edit.status.code(), Some(1));
    let edit_err = stderr(&edit);
    assert!(
        edit_err.contains("Task ID TASK-1 is ambiguous; 2 files match:"),
        "{edit_err}"
    );
    assert!(edit_err.contains("Run 'backlog doctor' to preview a safe repair."));
    assert_eq!(fs::read(&first).expect("first"), first_bytes);
    assert_eq!(fs::read(&second).expect("second"), second_bytes);
    assert_eq!(collect_files(&project), before_files);

    let view = run(&project, &["task", "view", "1", "--plain"]);
    assert_eq!(view.status.code(), Some(1));
    assert!(stderr(&view).contains("Task ID TASK-1 is ambiguous; 2 files match:"));
    assert_eq!(fs::read(&first).expect("first"), first_bytes);
    assert_eq!(fs::read(&second).expect("second"), second_bytes);
    let _ = fs::remove_dir_all(project);
}
