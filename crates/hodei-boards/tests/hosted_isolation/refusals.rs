//! Local-vs-hosted refusal tests: callbacks, evidence runs,
//! git hooks and editor launches execute locally and are
//! refused without spawning in the hosted profile.

use super::*;

// ---- AC1: callbacks -------------------------------------------------------

#[test]
fn ac1_local_status_callback_executes_hosted_refuses_without_spawning() {
    use hodei_boards_backlog::status_callback::{
        execute_status_callback, CallbackProfile, StatusCallbackOptions,
    };
    let root = temp_root("callback");
    let local_sentinel = root.join("local-ran");
    let hosted_sentinel = root.join("hosted-ran");
    let options = |sentinel: &Path| StatusCallbackOptions {
        command: format!("touch {}", sentinel.display()),
        task_id: "TASK-1".to_string(),
        old_status: "To Do".to_string(),
        new_status: "Done".to_string(),
        task_title: "Hostile hook".to_string(),
        cwd: root.clone(),
    };
    let local =
        execute_status_callback(CallbackProfile::LocalCompatible, &options(&local_sentinel));
    assert!(local.success, "{local:?}");
    assert!(local_sentinel.exists(), "local sentinel must be created");
    let hosted = execute_status_callback(CallbackProfile::Hosted, &options(&hosted_sentinel));
    assert!(!hosted.success, "{hosted:?}");
    assert!(!hosted_sentinel.exists(), "hosted must never spawn sh -c");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn ac1_evidence_run_local_executes_hosted_blocked() {
    use hodei_boards_backlog::evidence::{execute_command, execute_command_with_profile};
    use hodei_boards_backlog::status_callback::CallbackProfile;
    use hodei_boards_core::ExecutionResult;
    let root = temp_root("evidence-run");
    let local_sentinel = root.join("local-ran");
    let hosted_sentinel = root.join("hosted-ran");
    let (code, result) = execute_command(&root, &format!("touch {}", local_sentinel.display()));
    assert_eq!((code, result), (0, ExecutionResult::Pass));
    assert!(local_sentinel.exists());
    let (code, result) = execute_command_with_profile(
        CallbackProfile::Hosted,
        &root,
        &format!("touch {}", hosted_sentinel.display()),
    );
    assert_eq!((code, result), (-1, ExecutionResult::Blocked));
    assert!(!hosted_sentinel.exists(), "hosted evidence must never run");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn ac1_git_hooks_run_locally_never_in_hosted_commit() {
    use hodei_boards_backlog::git_write::{commit_files, commit_files_hosted};
    use std::os::unix::fs::PermissionsExt;
    let root = copy_fixture("git-hooks");
    git(&root, &["init", "-q"]);
    git(&root, &["config", "user.email", "t@example.invalid"]);
    git(&root, &["config", "user.name", "Tester"]);
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "feat: initial"]);
    let sentinel = root.join("hook-ran");
    let hook = root.join(".git/hooks/pre-commit");
    std::fs::write(&hook, format!("#!/bin/sh\ntouch {}\n", sentinel.display())).expect("hook");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod hook");
    let project = ProjectContext::open(&root).expect("project");
    let task_file = root.join("backlog/tasks/task-1 - Alpha.md");
    let edit = |root: &Path, task_file: &Path, line: &str| {
        let mut content = std::fs::read_to_string(task_file).expect("task file");
        content.push_str(line);
        std::fs::write(task_file, content).expect("edit task");
        git(root, &["add", "--", &task_file.to_string_lossy()]);
    };
    edit(&root, &task_file, "\n<!-- hosted edit -->\n");
    commit_files_hosted(&project, "feat: hosted change", &[task_file.clone()])
        .expect("hosted commit");
    assert!(!sentinel.exists(), "hosted commit must not run hooks");
    edit(&root, &task_file, "\n<!-- local edit -->\n");
    commit_files(&project, "feat: local change", &[task_file]).expect("local commit");
    assert!(sentinel.exists(), "local commit keeps observed hooks");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn ac1_hosted_editor_open_refused_local_launches() {
    let root = copy_fixture("editor");
    let sentinel = root.join("editor-ran");
    let script = root.join("editor-sentinel.sh");
    std::fs::write(
        &script,
        format!("#!/bin/sh\ntouch {}\n", sentinel.display()),
    )
    .expect("editor script");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let config_path = root.join("backlog/config.yml");
    let mut config = std::fs::read_to_string(&config_path).expect("config");
    config.push_str(&format!("default_editor: \"{}\"\n", script.display()));
    std::fs::write(&config_path, config).expect("write config");
    // The launcher prefers EDITOR over configuration; pin it to
    // the sentinel script so the case is environment-independent.
    // SAFETY: this test process only; restored below.
    std::env::set_var("EDITOR", script.as_os_str());

    let sink = Arc::new(InMemoryAuditSink::new());
    let app = gated_app(
        &root,
        "acme",
        POLICY,
        HostedLimits::default(),
        Arc::clone(&sink),
    );
    let (status, _, body) = call(
        app,
        "POST",
        Some("tok-alice-SECRET"),
        "/api/docs/doc-1/open-in-editor",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(!sentinel.exists(), "hosted editor must never spawn");
    assert!(
        sink.records()
            .iter()
            .any(|r| r.outcome == "callback_denied" && r.action == "editor.open"),
        "{:?}",
        sink.records()
    );

    // Local profile: the same request launches the configured editor.
    let project = ProjectContext::open(&root).expect("project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let (status, _, body) = call(
        local_router(state),
        "POST",
        None,
        "/api/docs/doc-1/open-in-editor",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(sentinel.exists(), "local editor launch is preserved");
    std::env::remove_var("EDITOR");
    let _ = std::fs::remove_dir_all(&root);
}
