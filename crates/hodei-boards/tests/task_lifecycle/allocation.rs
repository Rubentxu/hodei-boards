//! ID allocation and lock contention: worktree information
//! through the git port reserves task IDs across worktrees
//! for both task creation and draft promotion, and lock
//! contention fails without changing files. The shared
//! fixtures live in the parent module.

use super::*;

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
