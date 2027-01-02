//! Explicit-selection gates on network fetch and the CLI:
//! no adapter call or write without an explicit order.

use super::*;

#[tokio::test]
async fn ac1_sync_fetch_never_calls_adapter_offline_or_unordered_manual_and_dry_run_persists_nothing(
) {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb77-fetch-{}-{}",
        std::process::id(),
        NOW
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("scratch");
    let store = Arc::new(
        SqliteOperationStore::open_local(&root.join("sync").join("boards.db")).expect("sync store"),
    );
    let remote = Arc::new(FakeRemote::default());
    let bundle: EffectiveBundle = PolicyBundleDraft::new("rev1", None, POLICY_READ)
        .publish()
        .expect("valid bundle");
    let sync = Arc::new(SyncService::new(
        Arc::new(HostedAuthorizer::new(bundle)),
        registry_with_source().await,
        remote.clone(),
        store.clone(),
    ));
    let alice = context_for("alice").await;
    let key = SyncCursorKey::new("acme", source_hrn(), REF).expect("sync key");

    remote.set_page(
        0,
        page(
            1,
            1,
            vec![
                RemoteEvent::upsert(1, "HDB-1", "remote-doc-1").expect("e1"),
                RemoteEvent::upsert(2, "HDB-2", "remote-doc-2").expect("e2"),
            ],
            1_000,
        ),
    );

    // Offline: zero adapter calls, provisional, nothing persisted.
    let offline = sync
        .sync_fetch(
            &alice,
            &source_hrn(),
            REF,
            1_000,
            &SyncPolicy::new(SyncMode::Offline),
        )
        .await
        .expect("offline advance");
    assert!(!offline.network_opened);
    assert!(offline.provisional);
    assert_eq!(offline.skipped_reason, Some("offline"));
    assert!(offline.staged.is_empty());
    assert_eq!(
        remote.calls(),
        Vec::<u64>::new(),
        "offline opened the network"
    );

    // Manual without an order: still no adapter call.
    let unordered = sync
        .sync_fetch(
            &alice,
            &source_hrn(),
            REF,
            1_000,
            &SyncPolicy::new(SyncMode::Manual).with_invocation(SyncInvocation::BackgroundEvent),
        )
        .await
        .expect("unordered advance");
    assert!(!unordered.network_opened);
    assert_eq!(
        unordered.skipped_reason,
        Some("manual-requires-explicit-order")
    );
    assert_eq!(remote.calls(), Vec::<u64>::new());

    // Terminal empty page after the first one: the paged preview
    // must ask past the first page (cursor 2) to know the remote
    // has nothing fresh left.
    remote.set_page(2, page(1, 1, vec![], 1_000));

    // Manual dry run: the adapter answers, but nothing persists.
    let dry = sync
        .sync_fetch(
            &alice,
            &source_hrn(),
            REF,
            1_000,
            &SyncPolicy::new(SyncMode::Manual).with_dry_run(true),
        )
        .await
        .expect("dry advance");
    assert!(dry.network_opened);
    assert!(dry.dry_run);
    let report = dry.report.expect("dry report");
    assert_eq!(report.applied, 2, "dry run previews what would persist");
    assert_eq!(report.cursor_before, 0);
    assert_eq!(report.cursor_after, 0, "dry run must not move the cursor");
    assert!(dry.staged.is_empty());
    assert_eq!(
        remote.calls(),
        vec![0, 2],
        "dry preview pages past the first page by cursor"
    );
    assert!(store.load_cursor(&key).await.expect("cursor").is_none());
    assert!(store.staged_events(&key).await.expect("staged").is_empty());

    // Explicit manual order without dry run: stages for real.
    let fetched = sync
        .sync_fetch(
            &alice,
            &source_hrn(),
            REF,
            1_010,
            &SyncPolicy::new(SyncMode::Manual),
        )
        .await
        .expect("manual advance");
    assert_eq!(fetched.report.expect("report").cursor_after, 2);
    assert_eq!(fetched.staged.len(), 2);
    assert_eq!(
        remote.calls(),
        vec![0, 2, 0, 2],
        "productive advance pages the whole download by cursor"
    );

    // Automatic background events may download without an order.
    remote.set_page(
        2,
        page(
            2,
            1,
            vec![RemoteEvent::tombstone(3, "HDB-2").expect("e3")],
            1_020,
        ),
    );
    remote.set_page(3, page(2, 1, vec![], 1_020));
    let automatic = sync
        .sync_fetch(
            &alice,
            &source_hrn(),
            REF,
            1_020,
            &SyncPolicy::new(SyncMode::Automatic).with_invocation(SyncInvocation::BackgroundEvent),
        )
        .await
        .expect("automatic advance");
    assert_eq!(automatic.staged.len(), 3);
    assert_eq!(remote.calls(), vec![0, 2, 0, 2, 2, 3]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_help_and_single_dry_run_write_nothing() {
    let (ok, stdout, stderr) = run_cli(Path::new("."), &["sync", "--help"]);
    assert!(ok, "stderr: {stderr}");
    assert!(stdout.contains("--dry-run"), "{stdout}");
    assert!(stdout.contains("--all"), "{stdout}");
    assert!(stdout.contains("offline"), "{stdout}");

    let root = unique_project("cli-dry");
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
    let (ok, stdout, stderr) = run_cli(
        &root,
        &[
            "sync",
            "--actor",
            "alice",
            "--token",
            &token,
            "--dry-run",
            "--json",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    let report: Value = serde_json::from_str(&stdout).expect("json report");
    assert_eq!(report["dryRun"], json!(true), "{report}");
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("would-publish"),
        "{report}"
    );
    assert!(report["published"].is_null(), "{report}");
    assert_eq!(snapshot_tree(&root), before, "CLI dry run wrote a byte");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_all_requires_explicit_selection_and_confirmation() {
    let empty = unique_project("cli-all-empty");
    let (ok, _stdout, stderr) = run_cli(&empty, &["sync", "--all", "--actor", "alice"]);
    assert!(!ok);
    assert!(stderr.contains("explicit selection"), "{stderr}");

    let root = unique_project("cli-all-yes");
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
    let before = snapshot_tree(&root);
    let (ok, _stdout, stderr) = run_cli(
        &empty,
        &[
            "sync",
            "--all",
            "--actor",
            "alice",
            "--source",
            root.to_str().expect("root"),
            "--token",
            &token,
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(!ok);
    assert!(stderr.contains("--yes"), "{stderr}");
    assert_eq!(snapshot_tree(&root), before, "unconfirmed --all wrote");
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&empty);
}
