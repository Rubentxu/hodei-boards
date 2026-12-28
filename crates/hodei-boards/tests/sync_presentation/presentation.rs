//! HDB-108 journeys: CLI and MCP share the four-state vocabulary, a
//! local receipt never reads as a remote confirmation, and two
//! independent clients observe a published change while
//! disconnecting keeps it pending.

use super::*;

#[test]
fn ac1_cli_distinguishes_local_application_from_remote_confirmation() {
    let root = unique_project("cli");
    write_task(&root, "TASK-1", "Alpha");

    // Publishing run, plain text: applied locally, remote pending,
    // and no bare promotion of the local receipt.
    let token = preview_title(&root, "Beta");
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
    assert!(stdout.contains("state=applied_local"), "{stdout}");
    assert!(stdout.contains("remotePending=true"), "{stdout}");
    assert!(stdout.contains("confirmedByReceipt=0"), "{stdout}");
    assert!(stdout.contains("awaitingRemoteConfirmation=1"), "{stdout}");
    assert!(
        stdout.contains("localReceipt (local file writes only; not a remote receipt)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("remoteConfirmation: none presented"),
        "{stdout}"
    );
    assert!(!stdout.contains("published confirmed="), "{stdout}");
    assert_eq!(load(&root, "TASK-1").title, "Beta");

    // Publishing run, JSON: the core local receipt count stays, but
    // the presentation derived from the same executed report claims
    // only applied_local and keeps the item awaiting remote.
    let token = preview_title(&root, "Gamma");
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
    assert_eq!(report["published"]["confirmed"], json!(1), "{report}");
    let presentation = &report["presentation"];
    assert_eq!(
        presentation["vocabulary"],
        json!(VOCABULARY),
        "{presentation}"
    );
    assert_eq!(
        presentation["items"][0]["state"],
        json!("applied_local"),
        "{presentation}"
    );
    assert_eq!(
        presentation["items"][0]["remotePending"],
        json!(true),
        "{presentation}"
    );
    assert_eq!(
        presentation["summary"]["confirmedByReceipt"],
        json!(0),
        "{presentation}"
    );
    assert_eq!(
        presentation["summary"]["awaitingRemoteConfirmation"],
        json!(1),
        "{presentation}"
    );
    assert_eq!(
        presentation["remoteReceiptPresent"],
        json!(false),
        "{presentation}"
    );

    // Dry run and offline stay prepared (nothing applied locally).
    let token = preview_title(&root, "Delta");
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
    assert_eq!(
        report["presentation"]["items"][0]["state"],
        json!("prepared"),
        "{report}"
    );

    let token = preview_title(&root, "Delta");
    let (ok, stdout, stderr) = run_cli(
        &root,
        &[
            "sync",
            "--actor",
            "alice",
            "--token",
            &token,
            "--mode",
            "offline",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    assert!(stdout.contains("state=prepared"), "{stdout}");
    assert!(stdout.contains("awaitingRemoteConfirmation=1"), "{stdout}");
    assert_eq!(load(&root, "TASK-1").title, "Gamma", "offline wrote");

    // --all plain never says a bare `ok` for a merely local success.
    let token = preview_title(&root, "Epsilon");
    let (ok, stdout, stderr) = run_cli(
        &root,
        &[
            "sync",
            "--all",
            "--yes",
            "--actor",
            "alice",
            "--source",
            root.to_str().expect("root"),
            "--token",
            &token,
            "--mode",
            "automatic",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    assert!(stdout.contains("state=applied_local"), "{stdout}");
    assert!(stdout.contains("confirmedByReceipt=0"), "{stdout}");
    assert!(!stdout.contains(": ok\n"), "{stdout}");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac1_mcp_uses_the_same_state_vocabulary_as_cli() {
    let root = unique_project("mcp");
    write_task(&root, "TASK-1", "Alpha");
    let mut session = Session::start(&root);
    session.initialize();

    // Preview through MCP: prepared, nothing written.
    let preview = session.call_tool(
        "task_change_preview",
        json!({
            "actor": "alice",
            "items": [{"taskId": "TASK-1", "edit": {"title": "Beta"}}]
        }),
    );
    let text = session.text(&preview);
    assert!(text.contains("state=prepared"), "{text}");
    let structured = &preview["result"]["structuredContent"];
    assert_eq!(
        structured["presentation"]["vocabulary"],
        json!(VOCABULARY),
        "{structured}"
    );
    assert_eq!(
        structured["presentation"]["items"][0]["state"],
        json!("prepared"),
        "{structured}"
    );
    let token = structured["token"].as_str().expect("token").to_string();

    // Apply through MCP: the local receipt is applied_local and
    // still pending remote; MCP must not call it confirmed remotely.
    let applied = session.call_tool(
        "task_change_apply",
        json!({"actor": "alice", "token": token, "batchId": "hdb108-mcp"}),
    );
    let text = session.text(&applied);
    assert!(text.contains("applied locally"), "{text}");
    assert!(text.contains("state=applied_local"), "{text}");
    assert!(text.contains("not confirmed_by_receipt"), "{text}");
    let structured = &applied["result"]["structuredContent"];
    assert_eq!(structured["receipt"]["confirmed"], json!(1), "{structured}");
    assert_eq!(
        structured["presentation"]["items"][0]["state"],
        json!("applied_local"),
        "{structured}"
    );
    assert_eq!(
        structured["presentation"]["summary"]["confirmedByReceipt"],
        json!(0),
        "{structured}"
    );
    assert_eq!(
        structured["presentation"]["summary"]["awaitingRemoteConfirmation"],
        json!(1),
        "{structured}"
    );
    assert_eq!(load(&root, "TASK-1").title, "Beta");

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ac2_two_clients_observe_published_change_and_disconnect_keeps_pending() {
    // Two independent local clients with the same starting task.
    let root_a = unique_project("client-a");
    let root_b = unique_project("client-b");
    write_task(&root_a, "TASK-1", "Alpha");
    write_task(&root_b, "TASK-1", "Alpha");

    // Client A publishes locally: its report proves a local write
    // only (applied_local, remote still pending).
    let token_a = preview_title(&root_a, "Beta");
    let ordered = SyncPolicy::new(SyncMode::Manual);
    let report_a = run_sync(&root_a, &token_a, &[], &ordered);
    let presented_a = present_sync_report(&report_a);
    assert_eq!(presented_a.items[0].state, SyncItemState::AppliedLocal);
    assert_eq!(presented_a.confirmed_by_receipt, 0);
    assert_eq!(presented_a.awaiting_remote_confirmation, 1);
    assert_eq!(load(&root_a, "TASK-1").title, "Beta");

    // The published file content becomes the downloaded replica for
    // client B, staged through B's own sync store (the SYN1
    // download artifact the local surface merges against).
    let published_path = load(&root_a, "TASK-1").file_path.expect("task path");
    let published_content = fs::read_to_string(&published_path).expect("published content");
    let store_b = Arc::new(SqliteOperationStore::in_memory().expect("store b"));
    let key_b = sync_key();
    store_b
        .persist_fetch(
            &key_b,
            &[RemoteEvent::upsert(1, "TASK-1", published_content).expect("event")],
            &rev(1),
            None,
            NOW,
            true,
            false,
        )
        .await
        .expect("stage download");
    let staged_b = store_b.staged_events(&key_b).await.expect("staged events");

    // Client B downloads and merges: it observes A's published
    // title together with its own status change, as an independent
    // client. Its local write is likewise only applied_local.
    let value_b = preview_changes(
        &project(&root_b),
        &binding(&root_b),
        &[PreviewItemRequest {
            task_id: "TASK-1".to_string(),
            edit: ChangeEdit {
                status: Some("In Progress".to_string()),
                ..ChangeEdit::default()
            },
        }],
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("preview b");
    let token_b = value_b["token"].as_str().expect("token b").to_string();
    let report_b = run_sync(&root_b, &token_b, &staged_b, &ordered);
    let presented_b = present_sync_report(&report_b);
    assert_eq!(presented_b.items[0].state, SyncItemState::AppliedLocal);
    assert_eq!(presented_b.awaiting_remote_confirmation, 1);
    let task_b = load(&root_b, "TASK-1");
    assert_eq!(task_b.title, "Beta", "client B observes A's publication");
    assert_eq!(
        load(&root_a, "TASK-1").title,
        "Beta",
        "client A observes it too"
    );

    // Disconnecting keeps the change pending: an offline run writes
    // nothing and every item stays prepared awaiting remote
    // confirmation.
    let token_off = preview_title(&root_b, "Gamma");
    let before = fs::read_to_string(load(&root_b, "TASK-1").file_path.expect("path"))
        .expect("before offline");
    let report_off = run_sync(
        &root_b,
        &token_off,
        &[],
        &SyncPolicy::new(SyncMode::Offline),
    );
    let presented_off = present_sync_report(&report_off);
    assert_eq!(presented_off.items[0].state, SyncItemState::Prepared);
    assert_eq!(presented_off.awaiting_remote_confirmation, 1);
    assert_eq!(presented_off.confirmed_by_receipt, 0);
    let after = fs::read_to_string(load(&root_b, "TASK-1").file_path.expect("path"))
        .expect("after offline");
    assert_eq!(before, after, "offline run wrote a byte");
    assert_eq!(load(&root_b, "TASK-1").title, "Beta");

    let _ = fs::remove_dir_all(&root_a);
    let _ = fs::remove_dir_all(&root_b);
}
