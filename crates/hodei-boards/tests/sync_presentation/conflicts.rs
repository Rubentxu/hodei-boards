//! Conflicts: a conflict is retained, presented as prepared and
//! stable on retry, through both the library and the real CLI
//! (which exits zero).

use super::*;

#[test]
fn hdb127_conflict_is_retained_presented_prepared_and_retry_is_stable() {
    let root = unique_project("hdb127-conflict");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview_title(&root, "Beta");
    // Staged remote replica diverged on the same field: title Gamma.
    let remote_content = task_file_content(&root, "TASK-1").replace("title: Alpha", "title: Gamma");
    let staged = vec![RemoteEvent::upsert(1, "TASK-1", remote_content).expect("event")];
    let policy = SyncPolicy::new(SyncMode::Automatic);

    let report = run_sync(&root, &token, &staged, &policy);
    let item = &report["items"][0];
    assert_eq!(item["outcome"], json!("conflicted"), "{report}");
    assert_eq!(item["disposition"], json!("conflict-retained"), "{report}");
    assert_eq!(item["conflicts"][0]["field"], json!("title"), "{report}");
    assert_eq!(
        item["conflicts"][0]["kind"],
        json!("value-diverged"),
        "{report}"
    );
    assert_eq!(item["conflicts"][0]["base"], json!("Alpha"), "{report}");
    assert_eq!(item["conflicts"][0]["local"], json!("Beta"), "{report}");
    assert_eq!(item["conflicts"][0]["remote"], json!("Gamma"), "{report}");
    assert_eq!(item["preservedCandidate"], json!(true), "{report}");
    assert!(report["published"].is_null(), "{report}");
    // Nothing was applied locally or remotely; file untouched.
    assert_eq!(load(&root, "TASK-1").title, "Alpha");
    let presented = present_sync_report(&report);
    assert_eq!(presented.items[0].state, SyncItemState::Prepared);
    assert_eq!(
        presented.items[0].disposition.as_deref(),
        Some("conflict-retained")
    );
    assert!(presented.items[0].remote_pending());
    assert_eq!(presented.confirmed_by_receipt, 0);
    assert_eq!(presented.awaiting_remote_confirmation, 1);

    // Retrying the same token against the same staged replica is
    // stable: same conflict, candidate still preserved, no overwrite.
    let retried = run_sync(&root, &token, &staged, &policy);
    assert_eq!(
        retried["items"][0]["outcome"],
        json!("conflicted"),
        "{retried}"
    );
    assert_eq!(
        retried["items"][0]["disposition"],
        json!("conflict-retained"),
        "{retried}"
    );
    assert_eq!(
        retried["items"][0]["conflicts"],
        report["items"][0]["conflicts"]
    );
    assert_eq!(retried["items"][0]["preservedCandidate"], json!(true));
    assert_eq!(load(&root, "TASK-1").title, "Alpha");
    assert_eq!(
        present_sync_report(&retried).items[0].state,
        SyncItemState::Prepared
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn hdb127_cli_conflict_report_exits_zero_and_presents_prepared() {
    // A completed report listing a conflict is not a run failure:
    // single-run CLI exits 0 and presents the item as prepared.
    let root = unique_project("hdb127-cli-conflict");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview_title(&root, "Beta");
    // The current file moves after the preview: local race.
    let path = load(&root, "TASK-1").file_path.expect("path");
    let raced = fs::read_to_string(&path)
        .expect("content")
        .replace("title: Alpha", "title: Gamma");
    fs::write(&path, raced).expect("race the file");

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
    assert!(
        ok,
        "conflict report must exit 0; stderr: {stderr} stdout: {stdout}"
    );
    assert!(stdout.contains("outcome=conflicted"), "{stdout}");
    assert!(stdout.contains("disposition=conflict-retained"), "{stdout}");
    assert!(stdout.contains("state=prepared"), "{stdout}");
    assert!(stdout.contains("remotePending=true"), "{stdout}");
    assert!(stdout.contains("confirmedByReceipt=0"), "{stdout}");
    // The newer current file is never overwritten by the conflict.
    assert_eq!(load(&root, "TASK-1").title, "Gamma");

    // JSON form carries the documented conflict keys verbatim.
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
    assert_eq!(
        report["items"][0]["outcome"],
        json!("conflicted"),
        "{report}"
    );
    assert_eq!(
        report["items"][0]["preservedCandidate"],
        json!(true),
        "{report}"
    );
    assert_eq!(
        report["items"][0]["conflicts"][0]["remote"],
        json!("Gamma"),
        "{report}"
    );
    assert_eq!(
        report["presentation"]["items"][0]["state"],
        json!("prepared"),
        "{report}"
    );
    let _ = fs::remove_dir_all(&root);
}
