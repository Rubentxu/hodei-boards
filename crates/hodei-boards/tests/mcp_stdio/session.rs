//! MCP session contract tests: initialization, project discovery and roots.

use serde_json::{json, Value};

use super::*;

#[test]
fn initialize_announces_the_protocol_and_the_project_surface() {
    let root = temporary("initialize");
    let root = project(&root);
    let mut session = Session::start(&root);
    let response = session.initialize();
    let result = response.get("result").expect("initialize result");
    assert_eq!(
        result.get("protocolVersion").and_then(Value::as_str),
        Some("2025-06-18")
    );
    assert_eq!(
        result
            .get("serverInfo")
            .and_then(|info| info.get("name"))
            .and_then(Value::as_str),
        Some("backlog.md")
    );
    assert_eq!(
        result
            .get("serverInfo")
            .and_then(|info| info.get("version"))
            .and_then(Value::as_str),
        Some("1.57.4")
    );
    assert!(result
        .get("instructions")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .contains("list the available resources"));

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
    assert!(names.contains(&"task_create".to_string()));
    assert!(names.contains(&"document_view".to_string()));
    assert!(names.contains(&"get_backlog_instructions".to_string()));
    assert!(
        !names.iter().any(|name| name.starts_with("workspace_")),
        "the workspace scope belongs to PAR-17"
    );
}

#[test]
fn the_task_schema_follows_the_configuration_of_the_project() {
    let root = temporary("schema");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    let tools = session.request("tools/list", json!({}));
    let enum_values = tools
        .get("result")
        .and_then(|result| result.get("tools"))
        .and_then(Value::as_array)
        .and_then(|tools| {
            tools
                .iter()
                .find(|tool| tool.get("name").and_then(Value::as_str) == Some("task_create"))
        })
        .and_then(|tool| tool.get("inputSchema"))
        .and_then(|schema| schema.get("properties"))
        .and_then(|properties| properties.get("status"))
        .and_then(|status| status.get("enum"))
        .and_then(Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect::<Vec<String>>()
        })
        .unwrap_or_default();
    assert!(enum_values.contains(&"Draft".to_string()));
    assert!(enum_values.contains(&"To Do".to_string()));
}

#[test]
fn a_project_without_configuration_exposes_init_required() {
    let root = temporary("fallback");
    let mut session = Session::start(&root);
    session.initialize();
    let tools = session.request("tools/list", json!({}));
    assert_eq!(
        tools
            .get("result")
            .and_then(|result| result.get("tools"))
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    let resources = session.request("resources/list", json!({}));
    let uris: Vec<String> = resources
        .get("result")
        .and_then(|result| result.get("resources"))
        .and_then(Value::as_array)
        .map(|resources| {
            resources
                .iter()
                .filter_map(|resource| resource.get("uri").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(uris, vec!["backlog://init-required".to_string()]);
    let read = session.request("resources/read", json!({"uri": "backlog://init-required"}));
    assert!(read
        .get("result")
        .and_then(|result| result.get("contents"))
        .and_then(Value::as_array)
        .map(|contents| !contents.is_empty())
        .unwrap_or(false));
}

#[test]
fn roots_reconfigure_the_project_and_refresh_schemas() {
    let base = temporary("roots");
    let uninit = base.join("uninit");
    std::fs::create_dir_all(&uninit).expect("create launch dir");
    let project_a = project_with_statuses(
        &base.join("proj-a"),
        "Project A",
        &["To Do", "In Progress", "Done"],
    );
    let project_b = project_with_statuses(&base.join("proj-b"), "Project B", &["Open", "Closed"]);

    let mut session = Session::start(&uninit);
    session.initialize_with_roots(true);

    let tools = session.request("tools/list", json!({}));
    assert_eq!(
        tools
            .get("result")
            .and_then(|result| result.get("tools"))
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    let resources = session.request("resources/list", json!({}));
    assert_eq!(
        resources
            .get("result")
            .and_then(|result| result.get("resources"))
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("uri"))
            .and_then(Value::as_str),
        Some("backlog://init-required")
    );

    session.roots = vec![project_b.display().to_string()];
    session.send(&json!({"jsonrpc": "2.0", "method": "notifications/roots/list_changed"}));
    let tools = session.request("tools/list", json!({}));
    let statuses = status_enum(&tools, "task_create");
    assert!(statuses.contains(&"Open".to_string()), "{statuses:?}");
    assert!(statuses.contains(&"Closed".to_string()), "{statuses:?}");
    assert!(
        session
            .received()
            .iter()
            .any(|line| line.contains("notifications/tools/list_changed")),
        "root changes announce the new registrations"
    );

    session.roots = vec![project_a.display().to_string()];
    session.send(&json!({"jsonrpc": "2.0", "method": "notifications/roots/list_changed"}));
    let tools = session.request("tools/list", json!({}));
    let statuses = status_enum(&tools, "task_create");
    assert!(statuses.contains(&"To Do".to_string()), "{statuses:?}");
    assert!(!statuses.contains(&"Open".to_string()), "{statuses:?}");

    session.roots = Vec::new();
    session.send(&json!({"jsonrpc": "2.0", "method": "notifications/roots/list_changed"}));
    let tools = session.request("tools/list", json!({}));
    assert_eq!(
        tools
            .get("result")
            .and_then(|result| result.get("tools"))
            .and_then(Value::as_array)
            .map(Vec::len),
        Some(0)
    );
    let resources = session.request("resources/list", json!({}));
    assert_eq!(
        resources
            .get("result")
            .and_then(|result| result.get("resources"))
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("uri"))
            .and_then(Value::as_str),
        Some("backlog://init-required")
    );
}

#[test]
fn multiple_roots_fail_persistently_and_recover() {
    let base = temporary("multi-roots");
    let uninit = base.join("uninit");
    std::fs::create_dir_all(&uninit).expect("create launch dir");
    let project_a = project_with_statuses(&base.join("proj-a"), "Project A", &["To Do", "Done"]);
    let project_b = project_with_statuses(&base.join("proj-b"), "Project B", &["Open", "Closed"]);

    let mut session = Session::start(&uninit);
    session.initialize_with_roots(true);
    session.roots = vec![
        project_a.display().to_string(),
        project_b.display().to_string(),
    ];
    let first = session.request("tools/list", json!({}));
    let error = first.get("error").expect("multi-root error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32602));
    assert!(error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .contains("Several Backlog roots are open."));
    let second = session.request("tools/list", json!({}));
    assert_eq!(second.get("error"), first.get("error"));

    session.roots = vec![project_b.display().to_string()];
    session.send(&json!({"jsonrpc": "2.0", "method": "notifications/roots/list_changed"}));
    let recovered = session.request("tools/list", json!({}));
    let statuses = status_enum(&recovered, "task_create");
    assert!(statuses.contains(&"Open".to_string()), "{statuses:?}");
}

#[test]
fn explicit_pin_ignores_client_roots() {
    let base = temporary("pinned");
    let launch = project_with_statuses(&base.join("launch"), "Launch", &["Ready"]);
    let pinned = project_with_statuses(&base.join("pinned"), "Pinned", &["Todo", "Doing"]);
    let pinned_arg = pinned.display().to_string();

    let mut session = Session::start_with(&launch, &["--cwd", pinned_arg.as_str()], &[]);
    session.initialize_with_roots(true);
    session.roots = vec![launch.display().to_string()];
    let tools = session.request("tools/list", json!({}));
    let statuses = status_enum(&tools, "task_create");
    assert!(statuses.contains(&"Todo".to_string()), "{statuses:?}");
    assert!(statuses.contains(&"Doing".to_string()), "{statuses:?}");
    assert!(!statuses.contains(&"Ready".to_string()), "{statuses:?}");

    let mut env_session =
        Session::start_with(&launch, &[], &[("BACKLOG_CWD", pinned_arg.as_str())]);
    env_session.initialize_with_roots(true);
    env_session.roots = vec![launch.display().to_string()];
    let tools = env_session.request("tools/list", json!({}));
    let statuses = status_enum(&tools, "task_create");
    assert!(statuses.contains(&"Todo".to_string()), "{statuses:?}");
    assert!(!statuses.contains(&"Ready".to_string()), "{statuses:?}");
}

#[test]
fn init_required_reports_the_launch_root_and_one_debug_block() {
    let root = temporary("init-required");
    let mut session = Session::start(&root);
    session.initialize_with_roots(true);
    let resources = session.request("resources/list", json!({}));
    let name = resources
        .get("result")
        .and_then(|result| result.get("resources"))
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(|item| item.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    assert!(
        name.contains(&format!("[{}]", root.display())),
        "unexpected name: {name}"
    );
    let read = session.request("resources/read", json!({"uri": "backlog://init-required"}));
    let text = read
        .get("result")
        .and_then(|result| result.get("contents"))
        .and_then(Value::as_array)
        .and_then(|contents| contents.first())
        .and_then(|item| item.get("text"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    assert_eq!(text.matches("## Debug").count(), 1, "{text}");
    assert_eq!(text.matches("Resolved directory:").count(), 1, "{text}");
    assert!(text.contains("No valid backlog project found"), "{text}");
}
