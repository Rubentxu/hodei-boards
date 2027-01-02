//! MCP anchored review contract tests (HDB-375): open, verdict
//! and show through the stdio surface share the CLI/API states
//! and REVIEW_* codes.

use serde_json::{json, Value};

use super::*;

#[test]
fn review_tools_open_verdict_show_share_states_and_codes() {
    let root = temporary("review-tools");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    let created = session.call_tool(
        "task_create",
        json!({"title": "Alpha", "description": "review body"}),
    );
    assert!(!is_error(&created), "{}", session.full_text(&created));

    // The catalog advertises the additive review tools.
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
        "task_review_open",
        "task_review_verdict",
        "task_review_show",
    ] {
        assert!(names.contains(&name.to_string()), "missing {name}");
    }

    let before = session.call_tool("task_review_show", json!({"id": "task-1"}));
    assert!(!is_error(&before), "{}", session.full_text(&before));
    assert_eq!(before["result"]["structuredContent"]["sessions"], json!([]));

    let opened = session.call_tool(
        "task_review_open",
        json!({"id": "task-1", "actor": "alice"}),
    );
    assert!(!is_error(&opened), "{}", session.full_text(&opened));
    let opened_json = opened["result"]["structuredContent"].clone();
    assert_eq!(opened_json["session"]["id"], json!("rev-1"));
    assert_eq!(opened_json["session"]["freshness"], json!("current"));
    assert_eq!(
        opened_json["package"]["fingerprint"]
            .as_str()
            .expect("fingerprint")
            .len(),
        64
    );
    assert!(session.text(&opened).contains("review rev-1 open"));

    let duplicate = session.call_tool(
        "task_review_open",
        json!({"id": "task-1", "actor": "alice"}),
    );
    assert!(is_error(&duplicate), "{}", session.full_text(&duplicate));
    assert_eq!(
        duplicate["result"]["structuredContent"]["code"],
        json!("REVIEW_DUPLICATE_OPEN")
    );

    let verdict = session.call_tool(
        "task_review_verdict",
        json!({"id": "task-1", "actor": "bob", "verdict": "approve", "reason": "looks good"}),
    );
    assert!(!is_error(&verdict), "{}", session.full_text(&verdict));
    let verdict_json = verdict["result"]["structuredContent"].clone();
    assert_eq!(verdict_json["id"], json!("verdict-1"));
    assert_eq!(verdict_json["authorizesClose"], json!(true));

    let duplicate_verdict = session.call_tool(
        "task_review_verdict",
        json!({"id": "task-1", "actor": "bob", "verdict": "approve", "reason": "again"}),
    );
    assert!(is_error(&duplicate_verdict));
    assert_eq!(
        duplicate_verdict["result"]["structuredContent"]["code"],
        json!("REVIEW_DUPLICATE_VERDICT")
    );

    let shown = session.call_tool("task_review_show", json!({"id": "task-1"}));
    assert!(!is_error(&shown), "{}", session.full_text(&shown));
    let show_json = shown["result"]["structuredContent"].clone();
    assert_eq!(show_json["sessions"][0]["state"], json!("decided"));
    assert_eq!(show_json["verdicts"][0]["authorizesClose"], json!(true));

    // An unauthorized actor (here: a subject carrying a
    // control character, rejected by the shared principal
    // hygiene after schema validation) is refused by the same
    // code the CLI and the local API answer with.
    let bad_actor = session.call_tool(
        "task_review_open",
        json!({"id": "task-1", "actor": "bad\nactor"}),
    );
    assert!(is_error(&bad_actor));
    assert_eq!(
        bad_actor["result"]["structuredContent"]["code"],
        json!("REVIEW_INVALID_ACTOR")
    );
}
