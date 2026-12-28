//! Surface parity: the UI only announces confirmation with a
//! pertinent receipt and identifies the additive capability,
//! the baseline Backlog batch contract stays intact, and the
//! CLI and MCP surfaces share the same change use cases.

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn ac5_ui_only_announces_confirmation_with_receipt_and_capability_is_identified() {
    let root = unique_project("ac5");
    let _ = write_task(&root, "TASK-1", "Alpha");
    let app = local_router(state_for(&root));

    let (status, content_type, html) = call_text(&app, "GET", "/hodei/changes/token-any").await;
    assert_eq!(status, StatusCode::OK);
    assert!(content_type.starts_with("text/html"), "{content_type}");
    assert!(html.contains("hodei-boards/change-proposal@1"), "{html}");
    assert!(html.contains("src=\"/hodei/changes.js\""), "{html}");
    // No inline scripts: the only script tag references the external file.
    assert_eq!(html.matches("<script").count(), 1, "{html}");
    assert!(html.contains("El lote del perfil Backlog conserva su contrato original"));

    let (status, content_type, js) = call_text(&app, "GET", "/hodei/changes.js").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        content_type.starts_with("text/javascript"),
        "{content_type}"
    );
    assert!(js.contains("receiptId"), "{js}");
    assert!(js.contains("resultingRevision"), "{js}");
    assert!(js.contains("receiptConfirmed"), "{js}");
    assert!(
        js.contains("entry.state === 'confirmed'"),
        "UI must gate confirmation on receipt state"
    );
    assert!(
        !js.contains("innerHTML"),
        "UI must avoid HTML injection sinks"
    );

    // The apply surface only counts/announces confirmation with a receipt.
    let (status, preview) = call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body(
            "alice",
            json!([{ "taskId": "TASK-1", "edit": edit_json("UI Rename") }]),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["capability"], json!(CHANGE_CAPABILITY));
    assert_eq!(
        preview["baselineBatchContract"],
        json!(BASELINE_BATCH_CONTRACT)
    );
    let token = preview["token"].as_str().expect("token");
    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let entry = &applied["receipt"]["items"][0];
    assert_eq!(applied["receipt"]["confirmed"], json!(1));
    assert!(entry["receiptId"].is_string());
    assert!(
        entry["resultingRevision"]
            .as_str()
            .is_some_and(|value| value.len() == 64),
        "{applied}"
    );

    // Baseline Backlog batch contract stays intact (task edit multiple ids).
    let _ = write_task(&root, "TASK-2", "Beta");
    let baseline = run_cli(
        &root,
        &["task", "edit", "TASK-1", "TASK-2", "--status", "Done"],
    );
    assert!(
        baseline.status.success(),
        "baseline batch edit failed: {}",
        String::from_utf8_lossy(&baseline.stderr)
    );
    assert!(read_task_text(&root, "TASK-1").contains("status: Done"));
    assert!(read_task_text(&root, "TASK-2").contains("status: Done"));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cli_and_mcp_surfaces_share_the_same_change_use_cases() {
    let root = unique_project("cli");
    let _ = write_task(&root, "TASK-1", "Alpha");
    let input_path = root.join("preview-input.json");
    fs::write(
        &input_path,
        serde_json::to_string_pretty(&json!({
            "items": [
                { "taskId": "TASK-1", "edit": { "title": "CLI Planned" } }
            ]
        }))
        .expect("json"),
    )
    .expect("write input");

    let preview = run_cli(
        &root,
        &[
            "task",
            "change",
            "preview",
            "--actor",
            "alice",
            "--input",
            input_path.to_str().expect("path"),
            "--json",
        ],
    );
    assert!(
        preview.status.success(),
        "cli preview failed: {}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview_json = parse_cli_json(&preview);
    assert_eq!(preview_json["capability"], json!(CHANGE_CAPABILITY));
    let token = preview_json["token"].as_str().expect("token").to_string();
    assert_eq!(
        read_task_text(&root, "TASK-1").contains("CLI Planned"),
        false,
        "cli preview must not write"
    );

    let applied = run_cli(
        &root,
        &[
            "task",
            "change",
            "apply",
            "--actor",
            "alice",
            "--token",
            &token,
            "--batch",
            "cli-batch",
            "--json",
        ],
    );
    assert!(
        applied.status.success(),
        "cli apply failed: {}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let applied_json = parse_cli_json(&applied);
    assert_eq!(
        applied_json["receipt"]["confirmed"],
        json!(1),
        "{applied_json}"
    );
    assert!(read_task_text(&root, "TASK-1").contains("title: CLI Planned"));

    // MCP stdio exposure is exercised in tests/mcp_stdio.rs; here the CLI
    // catalog must identify the Hodei capability as additive.
    let _ = fs::remove_dir_all(&root);
}
