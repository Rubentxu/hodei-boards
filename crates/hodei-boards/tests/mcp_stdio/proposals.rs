//! MCP change proposal contract tests: preview, apply, view and redo flows.

use serde_json::{json, Value};

use super::*;

#[test]
fn change_proposal_tools_preview_apply_view_draft_and_redo_share_use_cases() {
    let root = temporary("change-tools");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    let created = session.call_tool(
        "task_create",
        json!({"title": "Alpha", "description": "change body"}),
    );
    assert!(!is_error(&created), "{}", session.full_text(&created));

    // The catalog advertises the additive Hodei change-proposal tools.
    let tools = session.request("tools/list", json!({}));
    let names: Vec<String> = tools
        .get("result")
        .and_then(|result| result.get("tools"))
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool.get("name").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    for name in [
        "task_change_preview",
        "task_change_apply",
        "task_change_view",
        "task_change_draft",
        "task_change_redo",
    ] {
        assert!(names.contains(&name.to_string()), "missing {name}");
    }

    // Preview is deterministic and writes nothing.
    let preview = session.call_tool(
        "task_change_preview",
        json!({
            "actor": "alice",
            "items": [{"taskId": "task-1", "edit": {"title": "CLI Planned"}}]
        }),
    );
    assert!(!is_error(&preview), "{}", session.full_text(&preview));
    let preview_json = preview["result"]["structuredContent"].clone();
    assert_eq!(
        preview_json["capability"],
        json!("hodei-boards/change-proposal@1")
    );
    assert_eq!(
        preview_json["baselineBatchContract"],
        json!("backlog.md/batch@baseline")
    );
    let token = preview_json["token"].as_str().expect("token").to_string();
    assert!(token.starts_with("hdbprev1-"), "{token}");
    let before = session.call_tool("task_view", json!({"id": "task-1"}));
    assert!(session.text(&before).contains("Alpha"));

    // Re-read and draft preservation through the same use cases.
    let viewed = session.call_tool(
        "task_change_view",
        json!({"actor": "alice", "token": token}),
    );
    assert!(!is_error(&viewed), "{}", session.full_text(&viewed));
    assert!(viewed["result"]["structuredContent"]["items"][0]["conflict"].is_null());
    let draft = session.call_tool(
        "task_change_draft",
        json!({
            "actor": "alice",
            "token": token,
            "taskId": "TASK-1",
            "proposedContent": "candidate content",
            "reason": "manual"
        }),
    );
    assert!(!is_error(&draft), "{}", session.full_text(&draft));
    assert_eq!(
        draft["result"]["structuredContent"]["preserved"],
        json!(true)
    );

    // Redo builds a fresh token bound to the same actor.
    let redone = session.call_tool(
        "task_change_redo",
        json!({"actor": "alice", "token": token}),
    );
    assert!(!is_error(&redone), "{}", session.full_text(&redone));
    let redone_json = redone["result"]["structuredContent"].clone();
    assert_eq!(redone_json["replacesToken"], json!(token));
    let new_token = redone_json["token"]
        .as_str()
        .expect("new token")
        .to_string();
    assert_ne!(new_token, token);

    // A token cannot be moved to another actor surface.
    let stolen = session.call_tool(
        "task_change_apply",
        json!({"actor": "bob", "token": new_token}),
    );
    assert!(is_error(&stolen));
    assert_eq!(
        stolen["result"]["structuredContent"]["code"],
        json!("PREVIEW_TOKEN_NOT_TRANSFERABLE")
    );

    // Apply reports a confirmed receipt and writes the proposal once.
    let applied = session.call_tool(
        "task_change_apply",
        json!({"actor": "alice", "token": new_token, "batchId": "mcp-batch"}),
    );
    assert!(!is_error(&applied), "{}", session.full_text(&applied));
    let applied_json = applied["result"]["structuredContent"].clone();
    assert_eq!(applied_json["receipt"]["confirmed"], json!(1));
    let entry = &applied_json["receipt"]["items"][0];
    assert_eq!(entry["state"], json!("confirmed"));
    assert!(entry["receiptId"]
        .as_str()
        .expect("receipt id")
        .starts_with("rcpt-"));
    let after = session.call_tool("task_view", json!({"id": "task-1"}));
    assert!(session.text(&after).contains("CLI Planned"));

    // Baseline batch edit contract stays intact.
    let created_two = session.call_tool("task_create", json!({"title": "Beta"}));
    assert!(
        !is_error(&created_two),
        "{}",
        session.full_text(&created_two)
    );
    let baseline = session.call_tool("task_edit", json!({"id": "task-1", "status": "Done"}));
    assert!(!is_error(&baseline), "{}", session.full_text(&baseline));
    let done = session.call_tool("task_view", json!({"id": "task-1"}));
    assert!(session.text(&done).contains("Done"));

    let _ = std::fs::remove_dir_all(&root);
}
