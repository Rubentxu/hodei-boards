//! Fail-closed paths: permission holds keep items prepared and the
//! token reusable after the grant, and run errors abort without a
//! report while the help text matches the real binary.

use super::*;

#[test]
fn hdb127_permissions_hold_fail_closed_and_token_stays_reusable() {
    // Sensitive decision without its specific grant: held, nothing
    // written, and the same token publishes once the grant is given.
    let root = unique_project("hdb127-sensitive");
    write_task(&root, "TASK-1", "Alpha");
    let before = task_file_content(&root, "TASK-1");
    let token = preview_edit(
        &root,
        ChangeEdit {
            check_acceptance_criteria: vec![1],
            ..ChangeEdit::default()
        },
    );
    let held = run_sync(&root, &token, &[], &SyncPolicy::new(SyncMode::Automatic));
    let item = &held["items"][0];
    assert_eq!(item["disposition"], json!("hold-sensitive"), "{held}");
    assert_eq!(
        item["sensitiveDecisions"],
        json!(["accept-criteria"]),
        "{held}"
    );
    assert_eq!(
        item["missingAuthority"],
        json!(["accept-criteria"]),
        "{held}"
    );
    assert!(held["published"].is_null(), "{held}");
    assert_eq!(task_file_content(&root, "TASK-1"), before, "held run wrote");
    let presented_held = present_sync_report(&held);
    assert_eq!(presented_held.items[0].state, SyncItemState::Prepared);
    assert_eq!(presented_held.applied_local, 0);
    assert_eq!(presented_held.confirmed_by_receipt, 0);

    let granted = SyncPolicy::new(SyncMode::Automatic)
        .with_decisions(hodei_boards_core::DecisionAuthority::none().grant_accept_criteria());
    let published = run_sync(&root, &token, &[], &granted);
    assert_eq!(
        published["items"][0]["disposition"],
        json!("publish"),
        "{published}"
    );
    assert_eq!(
        published["items"][0]["missingAuthority"],
        json!([]),
        "{published}"
    );
    assert_eq!(
        present_sync_report(&published).items[0].state,
        SyncItemState::AppliedLocal
    );
    let granted_content = task_file_content(&root, "TASK-1");
    assert!(
        granted_content.contains("[x]") && granted_content.contains("criterion one"),
        "{granted_content}"
    );
    assert!(
        !granted_content.contains("- [ ] criterion one"),
        "{granted_content}"
    );
    let _ = fs::remove_dir_all(&root);

    // Assisted mode publishes only the allow-listed: unlisted is held.
    let root = unique_project("hdb127-assisted");
    write_task(&root, "TASK-1", "Alpha");
    let before = task_file_content(&root, "TASK-1");
    let token = preview_title(&root, "Beta");
    let unlisted = run_sync(&root, &token, &[], &SyncPolicy::new(SyncMode::Assisted));
    assert_eq!(
        unlisted["items"][0]["disposition"],
        json!("hold-not-listed"),
        "{unlisted}"
    );
    assert_eq!(
        unlisted["items"][0]["allowListed"],
        json!(false),
        "{unlisted}"
    );
    assert!(unlisted["published"].is_null(), "{unlisted}");
    assert_eq!(task_file_content(&root, "TASK-1"), before);
    assert_eq!(
        present_sync_report(&unlisted).items[0].state,
        SyncItemState::Prepared
    );
    let listed_policy = SyncPolicy::new(SyncMode::Assisted).with_allow("TASK-1");
    let listed = run_sync(&root, &token, &[], &listed_policy);
    assert_eq!(
        listed["items"][0]["disposition"],
        json!("publish"),
        "{listed}"
    );
    assert_eq!(load(&root, "TASK-1").title, "Beta");
    let _ = fs::remove_dir_all(&root);

    // Visible scope fails closed: an invisible task never publishes
    // or confirms, whatever the mode and grants say.
    let root = unique_project("hdb127-visible");
    write_task(&root, "TASK-1", "Alpha");
    let before = task_file_content(&root, "TASK-1");
    let token = preview_title(&root, "Beta");
    let invisible = sync_changes(
        &project(&root),
        &token,
        &binding(&root),
        &[],
        &PreloadedClaims::new(),
        NOW,
        &SyncPolicy::new(SyncMode::Automatic),
        Some(&std::collections::BTreeSet::new()),
    )
    .expect("sync with empty visible scope still reports");
    assert_ne!(
        invisible["items"][0]["outcome"],
        json!("converged"),
        "{invisible}"
    );
    assert!(invisible["published"].is_null(), "{invisible}");
    assert_eq!(task_file_content(&root, "TASK-1"), before);
    let presented_invisible = present_sync_report(&invisible);
    assert_eq!(presented_invisible.items[0].state, SyncItemState::Prepared);
    assert_eq!(presented_invisible.applied_local, 0);
    assert_eq!(presented_invisible.confirmed_by_receipt, 0);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn hdb127_run_errors_abort_without_report_and_help_matches_real_binary() {
    // Library: an unknown preview token is a run error (Err with a
    // stable code), not a report, and writes nothing.
    let root = unique_project("hdb127-errors");
    write_task(&root, "TASK-1", "Alpha");
    let before = task_file_content(&root, "TASK-1");
    let error = sync_changes(
        &project(&root),
        "hdbprev1-00000000000000000000000000000000",
        &binding(&root),
        &[],
        &PreloadedClaims::new(),
        NOW,
        &SyncPolicy::new(SyncMode::Automatic),
        None,
    )
    .expect_err("unknown token must abort");
    assert_eq!(error.code(), "NOT_FOUND", "{error:?}");
    assert_eq!(task_file_content(&root, "TASK-1"), before);

    // CLI: the same failure prints the stable code and exits 1.
    let (ok, stdout, stderr) = run_cli(
        &root,
        &[
            "sync",
            "--actor",
            "alice",
            "--token",
            "hdbprev1-00000000000000000000000000000000",
            "--mode",
            "automatic",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(!ok, "stdout: {stdout} stderr: {stderr}");
    assert!(
        stderr.contains("NOT_FOUND"),
        "stderr: {stderr} stdout: {stdout}"
    );
    let _ = fs::remove_dir_all(&root);

    // Help executed from the real binary documents every guarantee
    // this task pins, using the same JSON keys the runs below emit.
    let (ok, help, stderr) = run_cli(Path::new("."), &["sync", "--help"]);
    assert!(ok, "stderr: {stderr}");
    for word in [
        "prepared",
        "applied_local",
        "pending_remote",
        "confirmed_by_receipt",
        "never claim this state",
        "conflict-retained",
        "items[].conflicts",
        "preservedCandidate",
        "hold-sensitive",
        "hold-not-listed",
        "missingAuthority",
        "sensitiveDecisions",
        "Retry:",
        "Cancellation:",
        "no cancel flag or token",
        "Errors and exit status:",
        "NOT_FOUND",
    ] {
        assert!(help.contains(word), "sync --help missing {word}: {help}");
    }

    // Executed JSON carries the documented conflict/hold keys.
    let root = unique_project("hdb127-help-json");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview_edit(
        &root,
        ChangeEdit {
            check_acceptance_criteria: vec![1],
            ..ChangeEdit::default()
        },
    );
    let (ok, stdout, stderr) = run_cli(
        &root,
        &[
            "sync",
            "--actor",
            "alice",
            "--token",
            &token,
            "--mode",
            "automatic",
            "--json",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    let report: Value = serde_json::from_str(&stdout).expect("json report");
    let item = &report["items"][0];
    assert_eq!(item["disposition"], json!("hold-sensitive"), "{report}");
    assert_eq!(
        item["missingAuthority"],
        json!(["accept-criteria"]),
        "{report}"
    );
    assert_eq!(
        item["sensitiveDecisions"],
        json!(["accept-criteria"]),
        "{report}"
    );
    assert!(item.get("conflicts").is_some(), "{report}");
    assert!(item.get("preservedCandidate").is_some(), "{report}");
    assert_eq!(
        report["presentation"]["items"][0]["state"],
        json!("prepared"),
        "{report}"
    );

    // Retry through the real binary with the missing grant on the
    // same token: publishes locally, still pending remote.
    let (ok, stdout, stderr) = run_cli(
        &root,
        &[
            "sync",
            "--actor",
            "alice",
            "--token",
            &token,
            "--mode",
            "automatic",
            "--authorize-accept-criteria",
            "--json",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    let report: Value = serde_json::from_str(&stdout).expect("json report");
    assert_eq!(
        report["presentation"]["items"][0]["state"],
        json!("applied_local"),
        "{report}"
    );
    assert_eq!(
        report["presentation"]["summary"]["confirmedByReceipt"],
        json!(0),
        "{report}"
    );
    let granted_content = task_file_content(&root, "TASK-1");
    assert!(
        granted_content.contains("[x]") && granted_content.contains("criterion one"),
        "{granted_content}"
    );
    assert!(
        !granted_content.contains("- [ ] criterion one"),
        "{granted_content}"
    );
    let _ = fs::remove_dir_all(&root);
}
