//! Tests for task locks, expected revisions and concurrent creation
//! and editing.

use super::*;

#[test]
fn expected_revision_rejects_external_change_after_lock_reread() {
    let project = unique_project("revision");
    let path = write_task(&project, "task-1 - Original.md", TASK_BASE);

    let revision = sha256_hex(&fs::read(&path).expect("read initial"));
    let valid = run(
        &project,
        &[
            "task",
            "edit",
            "1",
            "--expected-revision",
            &revision,
            "--add-label",
            "fresh",
        ],
    );
    assert!(valid.status.success(), "stderr: {}", stderr(&valid));
    let after_valid = fs::read(&path).expect("read after valid edit");
    let valid_parsed = parse_task(
        std::str::from_utf8(&after_valid).expect("utf8"),
        Some(&path),
    )
    .expect("parse");
    assert!(valid_parsed.labels.iter().any(|label| label == "fresh"));
    let stale_revision = sha256_hex(&after_valid);

    let original = String::from_utf8(after_valid).expect("utf8");
    let externally_changed = original.replace(
        "dependencies: []\n",
        "dependencies: []\nexternal_note: changed-outside\n",
    );
    assert_ne!(original, externally_changed);
    fs::write(&path, &externally_changed).expect("external change");
    let external_bytes = fs::read(&path).expect("read external");
    let stale = run(
        &project,
        &[
            "task",
            "edit",
            "1",
            "--expected-revision",
            &stale_revision,
            "--add-label",
            "stale",
        ],
    );
    assert_eq!(stale.status.code(), Some(1));
    let stale_err = stderr(&stale);
    assert!(
        stale_err
            .contains("Task TASK-1 has changed. Refresh and discard your edits before saving."),
        "{stale_err}"
    );
    assert!(stale_err.contains("No changes were applied."));
    assert_eq!(fs::read(&path).expect("stale read"), external_bytes);
    let rejected = parse_task(&externally_changed, Some(&path)).expect("parse rejected");
    assert!(!rejected.labels.iter().any(|label| label == "stale"));

    let external_revision = sha256_hex(&external_bytes);
    let context = ProjectContext::open(&project).expect("open project");
    let guard = acquire_task_lock(&context, "TASK-1", &path).expect("hold task lock");
    let blocked = run(
        &project,
        &[
            "task",
            "edit",
            "1",
            "--expected-revision",
            &external_revision,
            "--add-label",
            "blocked",
        ],
    );
    assert_eq!(blocked.status.code(), Some(1));
    let blocked_err = stderr(&blocked);
    assert!(
        blocked_err.contains(
            "Edit failed: TASK-1 is being modified by another process; retry if appropriate."
        ),
        "lock contention must be reported before revision comparison: {blocked_err}"
    );
    assert_eq!(fs::read(&path).expect("blocked read"), external_bytes);
    drop(guard);

    let retried = run(
        &project,
        &[
            "task",
            "edit",
            "1",
            "--expected-revision",
            &external_revision,
            "--add-label",
            "blocked",
        ],
    );
    assert!(retried.status.success(), "stderr: {}", stderr(&retried));
    let final_text = fs::read_to_string(&path).expect("read final");
    assert!(final_text.contains("external_note: changed-outside"));
    let final_parsed = parse_task(&final_text, Some(&path)).expect("parse final");
    assert!(final_parsed.labels.iter().any(|label| label == "blocked"));
    let _ = fs::remove_dir_all(project);
}

#[test]
fn held_task_lock_returns_contract_error_and_releases() {
    let project = unique_project("lock");
    let path = write_task(&project, "task-1 - Original.md", TASK_BASE);
    let before = fs::read(&path).expect("read before");

    let context = ProjectContext::open(&project).expect("open project");
    let guard = acquire_task_lock(&context, "TASK-1", &path).expect("acquire lock");
    let contended = run(&project, &["task", "edit", "1", "--status", "Done"]);
    assert_eq!(contended.status.code(), Some(1));
    assert!(stderr(&contended).contains(
        "Edit failed: TASK-1 is being modified by another process; retry if appropriate."
    ));
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    drop(guard);

    let retried = run(&project, &["task", "edit", "1", "--status", "Done"]);
    assert!(retried.status.success(), "stderr: {}", stderr(&retried));
    let after = fs::read_to_string(&path).expect("read after");
    let parsed = parse_task(&after, Some(&path)).expect("parse after");
    assert_eq!(parsed.status, "Done");
    let _ = fs::remove_dir_all(project);
}

#[test]
fn concurrent_creates_allocate_unique_ids() {
    let project = unique_project("create-race");
    let mut children = Vec::new();
    for index in 0..8 {
        let title = format!("Concurrent {index}");
        let child = command(&project, &["task", "create", &title])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn create");
        children.push(child);
    }
    let mut ids = BTreeSet::new();
    for child in children {
        let output = child.wait_with_output().expect("wait create");
        assert!(
            output.status.success(),
            "create failed: {}",
            stderr(&output)
        );
        let text = stdout(&output);
        let id = text
            .lines()
            .find_map(|line| line.strip_prefix("Created task "))
            .map(str::trim)
            .expect("created id")
            .to_string();
        assert!(ids.insert(id), "duplicate ID allocated: {text}");
    }
    assert_eq!(ids.len(), 8);
    let expected: BTreeSet<String> = (1..=8).map(|number| format!("TASK-{number}")).collect();
    assert_eq!(ids, expected);
    let tasks: Vec<PathBuf> = fs::read_dir(project.join("backlog/tasks"))
        .expect("read tasks")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    assert_eq!(tasks.len(), 8);
    let _ = fs::remove_dir_all(project);
}

#[test]
fn concurrent_edits_never_lose_successful_updates() {
    let project = unique_project("edit-race");
    let created = run(&project, &["task", "create", "Race target"]);
    assert!(created.status.success(), "stderr: {}", stderr(&created));
    let task_path = fs::read_dir(project.join("backlog/tasks"))
        .expect("read tasks")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "md"))
        .expect("created task file");

    let mut children = Vec::new();
    for index in 0..16 {
        let label = format!("label-{index}");
        let child = command(&project, &["task", "edit", "1", "--add-label", &label])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn edit");
        children.push((label, child));
    }

    let mut succeeded = Vec::new();
    let mut contended = Vec::new();
    for (label, child) in children {
        let output = child.wait_with_output().expect("wait edit");
        if output.status.success() {
            assert!(stdout(&output).contains("Updated task TASK-1"));
            succeeded.push(label);
        } else {
            assert_eq!(output.status.code(), Some(1), "unexpected exit");
            let error = stderr(&output);
            assert!(
                error.contains(
                    "Edit failed: TASK-1 is being modified by another process; retry if appropriate."
                ),
                "unexpected contention error: {error}"
            );
            contended.push(label);
        }
    }
    assert!(
        !succeeded.is_empty(),
        "at least one process must edit successfully"
    );

    let final_text = fs::read_to_string(&task_path).expect("read final task");
    let parsed = parse_task(&final_text, Some(&task_path)).expect("parse final task");
    for label in &succeeded {
        assert!(
            parsed.labels.iter().any(|value| value == label),
            "successful update {label} was lost: {final_text}"
        );
    }
    for label in &contended {
        assert!(
            !parsed.labels.iter().any(|value| value == label),
            "contended edit {label} must not be applied: {final_text}"
        );
    }
    assert_eq!(parsed.labels.len(), succeeded.len());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn concurrent_edits_with_the_same_expected_revision_never_lose_the_winner_update() {
    let project = unique_project("revision-race");
    let path = write_task(&project, "task-1 - Original.md", TASK_BASE);
    let revision = sha256_hex(&fs::read(&path).expect("read initial"));
    let mut children = Vec::new();
    for index in 0..8 {
        let label = format!("revision-{index}");
        let child = command(
            &project,
            &[
                "task",
                "edit",
                "1",
                "--expected-revision",
                &revision,
                "--add-label",
                &label,
            ],
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn expected revision edit");
        children.push((label, child));
    }
    let mut succeeded = Vec::new();
    for (label, child) in children {
        let output = child
            .wait_with_output()
            .expect("wait expected revision edit");
        if output.status.success() {
            succeeded.push(label);
        } else {
            assert_eq!(output.status.code(), Some(1), "unexpected exit");
            let error = stderr(&output);
            assert!(
                error.contains(
                    "Edit failed: TASK-1 is being modified by another process; retry if appropriate."
                ) || error.contains(
                    "Task TASK-1 has changed. Refresh and discard your edits before saving."
                ),
                "unexpected stale revision error: {error}"
            );
            assert!(
                error.contains("No changes were applied."),
                "stale revision error must be fail-closed: {error}"
            );
        }
    }
    assert_eq!(
        succeeded.len(),
        1,
        "exactly one writer with the same expected revision may commit"
    );
    let final_text = fs::read_to_string(&path).expect("read final");
    let parsed = parse_task(&final_text, Some(&path)).expect("parse final");
    assert_eq!(parsed.labels, succeeded);
    let _ = fs::remove_dir_all(project);
}

#[test]
fn dropping_a_lock_whose_directory_was_replaced_with_the_same_mtime_keeps_the_foreign_lock() {
    let project = unique_project("lock-identity");
    let path = write_task(&project, "task-1 - Original.md", TASK_BASE);
    let context = ProjectContext::open(&project).expect("open project");
    let guard = acquire_task_lock(&context, "TASK-1", &path).expect("acquire task lock");
    let lock_dir = project.join("backlog/.locks/task-task-1");
    let recorded = fs::metadata(&lock_dir)
        .expect("lock metadata")
        .modified()
        .expect("lock mtime");
    // Simulates stale reclaim and reacquisition that reproduces the recorded
    // mtime but uses a new directory inode.
    fs::remove_dir(&lock_dir).expect("reclaim stale lock");
    fs::create_dir(&lock_dir).expect("acquire foreign lock");
    fs::File::open(&lock_dir)
        .expect("open foreign lock")
        .set_modified(recorded)
        .expect("set foreign mtime");
    drop(guard);
    assert!(
        lock_dir.is_dir(),
        "a foreign lock with the same mtime must not be removed by the previous holder"
    );
    let after = fs::metadata(&lock_dir)
        .expect("foreign metadata")
        .modified()
        .expect("foreign mtime");
    assert_eq!(after, recorded, "foreign lock mtime must be untouched");
    let _ = fs::remove_dir_all(project);
}
