//! Sync mode policies over `sync_changes`: manual, offline,
//! assisted and automatic grants, source policy and conflicts.

use super::*;

#[test]
fn ac1_manual_background_skips_and_explicit_order_publishes() {
    let root = unique_project("manual");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );

    let background =
        SyncPolicy::new(SyncMode::Manual).with_invocation(SyncInvocation::BackgroundEvent);
    let skipped = run_sync(&root, &token, &[], &background);
    let entry = item(&skipped, "TASK-1");
    assert_eq!(
        entry["disposition"],
        json!("skipped-manual-order"),
        "{skipped}"
    );
    assert_eq!(entry["reason"], json!("manual-requires-explicit-order"));
    assert!(skipped["published"].is_null(), "{skipped}");
    let (task, _) = (load(&root, "TASK-1"), ());
    assert_eq!(task.title, "Alpha", "nothing synced without an order");

    let ordered = SyncPolicy::new(SyncMode::Manual);
    let report = run_sync(&root, &token, &[], &ordered);
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("publish"),
        "{report}"
    );
    assert_eq!(report["published"]["confirmed"], json!(1), "{report}");
    let merged = load(&root, "TASK-1");
    assert_eq!(merged.title, "Beta");
    assert_eq!(merged.status, "In Progress");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac1_offline_preview_is_provisional_and_writes_nothing() {
    let root = unique_project("offline");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );
    let before = snapshot_tree(&root);

    let report = run_sync(&root, &token, &[], &SyncPolicy::new(SyncMode::Offline));
    assert_eq!(report["provisional"], json!(true), "{report}");
    assert_eq!(report["dryRun"], json!(false));
    let entry = item(&report, "TASK-1");
    assert_eq!(entry["outcome"], json!("converged"));
    assert_eq!(entry["disposition"], json!("preview-only"));
    assert_eq!(entry["reason"], json!("offline"));
    assert!(report["published"].is_null(), "{report}");
    assert_eq!(snapshot_tree(&root), before, "offline wrote a byte");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac1_assisted_publishes_exclusively_the_allow_listed() {
    let root = unique_project("assisted");
    write_task(&root, "TASK-1", "One");
    write_task(&root, "TASK-2", "Two");
    let token = preview(
        &root,
        vec![
            (
                "TASK-1".to_string(),
                ChangeEdit {
                    title: Some("One Local".to_string()),
                    ..ChangeEdit::default()
                },
            ),
            (
                "TASK-2".to_string(),
                ChangeEdit {
                    title: Some("Two Local".to_string()),
                    ..ChangeEdit::default()
                },
            ),
        ],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );

    let policy = SyncPolicy::new(SyncMode::Assisted).with_allow("TASK-2");
    let report = run_sync(&root, &token, &[], &policy);
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("hold-not-listed"),
        "{report}"
    );
    assert_eq!(item(&report, "TASK-1")["allowListed"], json!(false));
    assert_eq!(
        item(&report, "TASK-2")["disposition"],
        json!("publish"),
        "{report}"
    );
    assert_eq!(report["published"]["confirmed"], json!(1), "{report}");
    // The unlisted task keeps exactly its remote state.
    let one = load(&root, "TASK-1");
    assert_eq!(one.title, "One");
    assert_eq!(one.status, "In Progress");
    assert_eq!(load(&root, "TASK-2").title, "Two Local");
    let _ = fs::remove_dir_all(&root);

    // An empty assisted list publishes nothing at all.
    let root = unique_project("assisted-empty");
    write_task(&root, "TASK-1", "One");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("One Local".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    let report = run_sync(&root, &token, &[], &SyncPolicy::new(SyncMode::Assisted));
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("hold-not-listed"),
        "{report}"
    );
    assert!(report["published"].is_null(), "{report}");
    assert_eq!(load(&root, "TASK-1").title, "One");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2_automatic_requires_specific_grant_for_acceptance() {
    let root = unique_project("accept");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                check_acceptance_criteria: vec![1],
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            title: Some("Remote Title".to_string()),
            ..EditTaskInput::default()
        },
    );

    let held = run_sync(&root, &token, &[], &SyncPolicy::new(SyncMode::Automatic));
    let entry = item(&held, "TASK-1");
    assert_eq!(entry["disposition"], json!("hold-sensitive"), "{held}");
    assert_eq!(
        entry["missingAuthority"],
        json!(["accept-criteria"]),
        "{held}"
    );
    assert!(held["published"].is_null(), "{held}");
    let current = load(&root, "TASK-1");
    assert!(
        !current.acceptance_criteria_items[0].checked,
        "acceptance held back"
    );
    assert_eq!(current.title, "Remote Title");

    let granted = SyncPolicy::new(SyncMode::Automatic)
        .with_decisions(DecisionAuthority::none().grant_accept_criteria());
    let report = run_sync(&root, &token, &[], &granted);
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("publish"),
        "{report}"
    );
    let merged = load(&root, "TASK-1");
    assert!(merged.acceptance_criteria_items[0].checked);
    assert_eq!(merged.title, "Remote Title");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2_automatic_requires_specific_grant_for_changing_criteria() {
    let root = unique_project("change-criteria");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                add_acceptance_criteria: vec!["new criterion".to_string()],
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );

    let held = run_sync(&root, &token, &[], &SyncPolicy::new(SyncMode::Automatic));
    let entry = item(&held, "TASK-1");
    assert_eq!(entry["disposition"], json!("hold-sensitive"), "{held}");
    assert_eq!(
        entry["missingAuthority"],
        json!(["change-criteria"]),
        "{held}"
    );
    assert_eq!(load(&root, "TASK-1").acceptance_criteria_items.len(), 2);

    let granted = SyncPolicy::new(SyncMode::Automatic)
        .with_decisions(DecisionAuthority::none().grant_change_criteria());
    let report = run_sync(&root, &token, &[], &granted);
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("publish"),
        "{report}"
    );
    let merged = load(&root, "TASK-1");
    assert_eq!(merged.acceptance_criteria_items.len(), 3);
    assert_eq!(merged.acceptance_criteria_items[2].text, "new criterion");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2_automatic_requires_specific_grant_for_deletion() {
    let root = unique_project("delete");
    write_task(&root, "TASK-1", "Alpha");
    // Empty local edit: the candidate equals the base, so the
    // staged tombstone converges to a deletion.
    let token = preview(&root, vec![("TASK-1".to_string(), ChangeEdit::default())]);
    let staged = vec![RemoteEvent::tombstone(1, "TASK-1").expect("tombstone")];

    let held = run_sync(
        &root,
        &token,
        &staged,
        &SyncPolicy::new(SyncMode::Automatic),
    );
    let entry = item(&held, "TASK-1");
    assert_eq!(entry["outcome"], json!("deleted"), "{held}");
    assert_eq!(entry["disposition"], json!("hold-sensitive"), "{held}");
    assert_eq!(entry["missingAuthority"], json!(["delete"]), "{held}");
    assert_eq!(held["deletionsApplied"], json!([]), "{held}");
    assert_eq!(
        load(&root, "TASK-1").title,
        "Alpha",
        "file preserved without grant"
    );

    let granted = SyncPolicy::new(SyncMode::Automatic)
        .with_decisions(DecisionAuthority::none().grant_delete());
    let report = run_sync(&root, &token, &staged, &granted);
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("publish"),
        "{report}"
    );
    assert_eq!(report["deletionsApplied"], json!(["TASK-1"]), "{report}");
    let remaining = task::load_tasks(&project(&root)).expect("load after delete");
    assert!(
        remaining.iter().all(|task| task.id != "TASK-1"),
        "task deleted with grant"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2_automatic_respects_source_policy_and_retains_conflicts() {
    // Source policy: a federated (not owned) source never publishes,
    // even with every specific grant present.
    let root = unique_project("source-policy");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );
    let federated = SyncPolicy::new(SyncMode::Automatic)
        .with_source(SourceSyncPolicy::new(true, true, false))
        .with_decisions(
            DecisionAuthority::none()
                .grant_accept_criteria()
                .grant_delete()
                .grant_change_criteria(),
        );
    let report = run_sync(&root, &token, &[], &federated);
    let entry = item(&report, "TASK-1");
    assert_eq!(entry["disposition"], json!("preview-only"), "{report}");
    assert_eq!(entry["reason"], json!("source-read-only"), "{report}");
    assert!(report["published"].is_null(), "{report}");
    assert_eq!(load(&root, "TASK-1").title, "Alpha");
    let _ = fs::remove_dir_all(&root);

    // Conflicts: retained with the candidate preserved, nothing
    // published, the remote state untouched.
    let root = unique_project("conflict");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            title: Some("Gamma".to_string()),
            ..EditTaskInput::default()
        },
    );
    let report = run_sync(&root, &token, &[], &SyncPolicy::new(SyncMode::Automatic));
    let entry = item(&report, "TASK-1");
    assert_eq!(entry["outcome"], json!("conflicted"), "{report}");
    assert_eq!(entry["disposition"], json!("conflict-retained"), "{report}");
    assert_eq!(entry["preservedCandidate"], json!(true), "{report}");
    assert!(report["published"].is_null(), "{report}");
    assert_eq!(load(&root, "TASK-1").title, "Gamma");
    let _ = fs::remove_dir_all(&root);
}
