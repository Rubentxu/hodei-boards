//! HDB-249 / S17 tests: distinguish local work, Git push state, and
//! Boards remote confirmation across CLI and shared snapshot views.

use super::*;
use hodei_boards::sync_presentation::{
    build_sync_workspace_snapshot, present_git_pushes, SyncPolicyView, SyncReadMetrics,
};
use hodei_boards_core::{
    requested_push_publication, transition_push_ref, PushEvidence, PushRefRequest, PushRefState,
};

fn sample_push(
    remote_ref: &str,
    expected_commit: &str,
    task_id: Option<&str>,
) -> hodei_boards_core::PushPublication {
    let mut push = requested_push_publication(
        Some("origin".to_string()),
        Some("git@example.com:hodei/boards.git".to_string()),
        "locator-digest-hdb249".to_string(),
        None,
        None,
        None,
        None,
        vec![PushRefRequest {
            local_ref: remote_ref.to_string(),
            local_commit: expected_commit.to_string(),
            remote_ref: remote_ref.to_string(),
            previous_remote_commit: "0".repeat(40),
        }],
    );
    push.task_id = task_id.map(ToString::to_string);
    push
}

#[test]
fn hdb249_ac1_offline_restart_reconcile_contrasts_revision_receipt_and_git_state() {
    let root = unique_project("hdb249-ac1");
    write_task(&root, "TASK-1", "Alpha");
    let before = task_file_content(&root, "TASK-1");
    let token = preview_title(&root, "Beta");

    // 1. Offline edit via real CLI: nothing written, provisional, prepared.
    let (ok, offline_stdout, offline_stderr) = run_cli(
        &root,
        &[
            "sync",
            "--actor",
            "alice",
            "--token",
            &token,
            "--mode",
            "offline",
            "--json",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {offline_stderr} stdout: {offline_stdout}");
    let offline_report: Value = serde_json::from_str(&offline_stdout).expect("offline json");
    assert_eq!(offline_report["provisional"], json!(true));
    assert_eq!(
        offline_report["presentation"]["items"][0]["state"],
        json!("prepared")
    );
    assert_eq!(
        task_file_content(&root, "TASK-1"),
        before,
        "offline run must not write"
    );

    // Track read-without-sync budget while live event stream is active.
    let mut metrics = SyncReadMetrics::new(true);
    assert!(
        !metrics.should_poll_idle(),
        "idle polling must stay off when event stream is active"
    );
    metrics.record_read();
    let offline_snap = build_sync_workspace_snapshot(&offline_report, &[], metrics);
    assert_eq!(offline_snap.metrics.read_calls, 1);
    assert_eq!(offline_snap.metrics.sync_calls, 0);
    assert!(!offline_snap.policy.allows_automatic_confirmation());
    assert!(offline_snap.has_pending_remote_items());
    assert!(!offline_snap.is_fully_reconciled());

    // 2. Restart (fresh CLI process reading persisted preview & task from disk)
    // and reconcile under automatic policy.
    metrics.record_sync();
    let (ok, plain_stdout, plain_stderr) = run_cli(
        &root,
        &[
            "sync",
            "--actor",
            "alice",
            "--token",
            &token,
            "--mode",
            "automatic",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {plain_stderr} stdout: {plain_stdout}");
    assert!(plain_stdout.contains("state=applied_local"), "{plain_stdout}");
    assert!(plain_stdout.contains("remotePending=true"), "{plain_stdout}");
    assert!(plain_stdout.contains("revision="), "{plain_stdout}");
    assert!(plain_stdout.contains("receiptId=rcpt-"), "{plain_stdout}");
    assert_eq!(load(&root, "TASK-1").title, "Beta");

    // 3. Re-read JSON report and contrast with Git push states.
    let (ok, json_stdout, json_stderr) = run_cli(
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
    assert!(ok, "stderr: {json_stderr} stdout: {json_stdout}");
    let reconciled_report: Value = serde_json::from_str(&json_stdout).expect("reconciled json");

    let push_requested = sample_push("refs/heads/feature", &"1".repeat(40), Some("TASK-1"));
    let mut push_confirmed = sample_push("refs/heads/confirm", &"2".repeat(40), Some("TASK-1"));
    transition_push_ref(
        &mut push_confirmed.refs[0],
        &PushEvidence::RemoteReferenceObserved {
            observed_commit: Some("2".repeat(40)),
        },
    );
    let mut push_integrated = sample_push("refs/heads/main", &"3".repeat(40), Some("TASK-1"));
    transition_push_ref(
        &mut push_integrated.refs[0],
        &PushEvidence::RemoteReferenceObserved {
            observed_commit: Some("3".repeat(40)),
        },
    );
    transition_push_ref(
        &mut push_integrated.refs[0],
        &PushEvidence::MergeObserved { integrated: true },
    );

    let snap = build_sync_workspace_snapshot(
        &reconciled_report,
        &[push_requested, push_confirmed, push_integrated],
        metrics,
    );
    assert_eq!(snap.queue.len(), 1);
    let entry = &snap.queue[0];
    assert_eq!(entry.state, SyncItemState::AppliedLocal);
    assert!(entry.local_receipt_id.as_deref().is_some_and(|id| id.starts_with("rcpt-")));
    assert!(entry.local_resulting_revision.is_some());
    assert!(entry.current_revision.is_some());
    assert!(entry.remote_receipt_id.is_none());
    assert!(entry.remote_pending);

    // Git push summary strictly distinguishes requested, confirmed, and integrated.
    assert_eq!(snap.git_pushes.requested, 1);
    assert_eq!(snap.git_pushes.confirmed, 1);
    assert_eq!(snap.git_pushes.integrated, 1);
    assert!(snap.git_pushes.has_unintegrated_pushes());
    assert!(!snap.is_fully_reconciled());

    // Requested push is never integrated or confirmed.
    let req_view = snap
        .git_pushes
        .refs
        .iter()
        .find(|r| r.remote_ref == "refs/heads/feature")
        .expect("requested ref");
    assert_eq!(req_view.state, PushRefState::Requested);
    assert!(!req_view.is_integrated());
    assert!(!req_view.is_confirmed_not_integrated());

    let conf_view = snap
        .git_pushes
        .refs
        .iter()
        .find(|r| r.remote_ref == "refs/heads/confirm")
        .expect("confirmed ref");
    assert!(conf_view.is_confirmed_not_integrated());
    assert!(!conf_view.is_integrated());

    let int_view = snap
        .git_pushes
        .refs
        .iter()
        .find(|r| r.remote_ref == "refs/heads/main")
        .expect("integrated ref");
    assert!(int_view.is_integrated());

    // JSON wire shape for GUI preserves the core presentation contract.
    let wire = snap.to_json();
    assert_eq!(
        wire["presentation"],
        reconciled_report["presentation"],
        "snapshot must preserve core presentation contract verbatim"
    );
    assert_eq!(wire["metrics"]["shouldPollIdle"], json!(false));
    assert_eq!(wire["gitPushes"]["requested"], json!(1));
    assert_eq!(wire["gitPushes"]["confirmed"], json!(1));
    assert_eq!(wire["gitPushes"]["integrated"], json!(1));
    assert_eq!(wire["isFullyReconciled"], json!(false));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn hdb249_ac2_conflict_preserves_both_versions_and_push_retry_does_not_duplicate() {
    let root = unique_project("hdb249-ac2");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview_title(&root, "Beta");
    let remote_content = task_file_content(&root, "TASK-1").replace("title: Alpha", "title: Gamma");
    let staged = vec![RemoteEvent::upsert(1, "TASK-1", remote_content).expect("event")];

    let report = run_sync(&root, &token, &staged, &SyncPolicy::new(SyncMode::Automatic));
    let mut metrics = SyncReadMetrics::new(false);
    assert!(metrics.should_poll_idle(), "fallback polling allowed when event stream inactive");
    metrics.record_retry();

    // Retry the same requested push twice: must not duplicate or auto-confirm.
    let first_push = sample_push("refs/heads/main", &"a".repeat(40), Some("TASK-1"));
    let repeated_push = sample_push("refs/heads/main", &"a".repeat(40), Some("TASK-1"));
    let summary = present_git_pushes(&[first_push.clone(), repeated_push.clone()]);
    assert_eq!(summary.refs.len(), 1, "retrying push must not duplicate");
    assert_eq!(summary.requested, 1);
    assert_eq!(summary.confirmed, 0);
    assert_eq!(summary.integrated, 0);

    let snap = build_sync_workspace_snapshot(&report, &[first_push, repeated_push], metrics);
    assert!(snap.has_local_conflicts());
    assert!(!snap.is_fully_reconciled());
    assert_eq!(snap.queue[0].preserved_candidate, true);
    assert_eq!(snap.queue[0].conflicts.len(), 1);
    let conflict = &snap.queue[0].conflicts[0];
    assert_eq!(conflict.field, "title");
    assert_eq!(conflict.base, Some(json!("Alpha")));
    assert_eq!(conflict.local, Some(json!("Beta")));
    assert_eq!(conflict.remote, Some(json!("Gamma")));
    assert_eq!(load(&root, "TASK-1").title, "Alpha");
    assert_eq!(snap.metrics.retries, 1);

    // Explicit policy guard: offline, manual, dry-run and provisional
    // never allow automatic confirmation.
    for report_json in [
        json!({"mode": "offline", "sourceAllowsPublish": true}),
        json!({"mode": "manual", "sourceAllowsPublish": true}),
        json!({"mode": "automatic", "dryRun": true, "sourceAllowsPublish": true}),
        json!({"mode": "automatic", "provisional": true, "sourceAllowsPublish": true}),
        json!({"mode": "automatic", "sourceAllowsPublish": false}),
    ] {
        let policy = SyncPolicyView::from_report(&report_json);
        assert!(
            !policy.allows_automatic_confirmation(),
            "policy must fail closed: {report_json}"
        );
    }

    // CLI plain output surfaces conflict field with both local and remote versions.
    let path = load(&root, "TASK-1").file_path.expect("path");
    let raced = fs::read_to_string(&path)
        .expect("content")
        .replace("title: Alpha", "title: Gamma");
    fs::write(&path, raced).expect("race file");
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
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    assert!(stdout.contains("conflict field=title"), "{stdout}");
    assert!(stdout.contains("local=\"Beta\""), "{stdout}");
    assert!(stdout.contains("remote=\"Gamma\""), "{stdout}");
    assert!(stdout.contains("preservedCandidate=true"), "{stdout}");
    assert_eq!(load(&root, "TASK-1").title, "Gamma");

    let _ = fs::remove_dir_all(&root);
}
