//! Protocol negotiation and dispatch of client messages.

use serde_json::{json, Map, Value};

use super::resources;
use super::tools;
use super::transport::Transport;
use super::Server;

/// Returns the JSON type label zod reports for a received value.
fn received_type(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

/// Builds one invalid_type issue of the oracle validation output.
fn invalid_type_issue(expected: &str, path: &[&str], received: &str) -> String {
    let mut issue = String::from("  {\n");
    issue.push_str(&format!("    \"expected\": \"{expected}\",\n"));
    issue.push_str("    \"code\": \"invalid_type\",\n");
    issue.push_str("    \"path\": [\n");
    for (index, segment) in path.iter().enumerate() {
        let comma = if index + 1 < path.len() { "," } else { "" };
        issue.push_str(&format!("      \"{segment}\"{comma}\n"));
    }
    issue.push_str("    ],\n");
    issue.push_str(&format!(
        "    \"message\": \"Invalid input: expected {expected}, received {received}\"\n"
    ));
    issue.push_str("  }");
    issue
}

/// Formats the issues array of a validation failure.
fn validation_message(issues: Vec<String>) -> String {
    format!("[\n{}\n]", issues.join(",\n"))
}

/// Checks a required string field and records an issue when it is missing or mistyped.
fn check_string(object: &Map<String, Value>, key: &str, path: &[&str], issues: &mut Vec<String>) {
    match object.get(key) {
        Some(Value::String(_)) => {}
        other => {
            let mut full = path.to_vec();
            full.push(key);
            issues.push(invalid_type_issue("string", &full, received_type(other)));
        }
    }
}

/// Checks an optional string field and records an issue when it is mistyped.
fn check_optional_string(
    object: &Map<String, Value>,
    key: &str,
    path: &[&str],
    issues: &mut Vec<String>,
) {
    if let Some(value) = object.get(key) {
        if !value.is_string() {
            let mut full = path.to_vec();
            full.push(key);
            issues.push(invalid_type_issue(
                "string",
                &full,
                received_type(Some(value)),
            ));
        }
    }
}

/// Checks an optional object field and returns it when it is an object.
fn check_optional_object<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    expected: &str,
    path: &[&str],
    issues: &mut Vec<String>,
) -> Option<&'a Map<String, Value>> {
    match object.get(key) {
        None => None,
        Some(Value::Object(value)) => Some(value),
        Some(other) => {
            let mut full = path.to_vec();
            full.push(key);
            issues.push(invalid_type_issue(
                expected,
                &full,
                received_type(Some(other)),
            ));
            None
        }
    }
}

/// Checks a required object field and returns it when it is an object.
fn check_object<'a>(
    object: &'a Map<String, Value>,
    key: &str,
    path: &[&str],
    issues: &mut Vec<String>,
) -> Option<&'a Map<String, Value>> {
    match object.get(key) {
        Some(Value::Object(value)) => Some(value),
        other => {
            let mut full = path.to_vec();
            full.push(key);
            issues.push(invalid_type_issue("object", &full, received_type(other)));
            None
        }
    }
}

/// Validates the request params of a method like the oracle MCP layer does.
fn validate_request_params(method: &str, params: Option<&Value>) -> Option<String> {
    let requires_object = matches!(
        method,
        "initialize" | "tools/call" | "resources/read" | "prompts/get"
    );
    if requires_object && params.is_none() {
        return Some(validation_message(vec![invalid_type_issue(
            "object",
            &["params"],
            "undefined",
        )]));
    }
    let Some(Value::Object(object)) = params else {
        return None;
    };
    let mut issues = Vec::new();
    match method {
        "initialize" => {
            check_string(object, "protocolVersion", &["params"], &mut issues);
            if let Some(capabilities) =
                check_object(object, "capabilities", &["params"], &mut issues)
            {
                for key in ["roots", "sampling", "elicitation"] {
                    if let Some(nested) = check_optional_object(
                        capabilities,
                        key,
                        "object",
                        &["params", "capabilities"],
                        &mut issues,
                    ) {
                        if key == "roots" {
                            if let Some(value) = nested.get("listChanged") {
                                if !value.is_boolean() {
                                    issues.push(invalid_type_issue(
                                        "boolean",
                                        &["params", "capabilities", "roots", "listChanged"],
                                        received_type(Some(value)),
                                    ));
                                }
                            }
                        }
                    }
                }
                check_optional_object(
                    capabilities,
                    "experimental",
                    "record",
                    &["params", "capabilities"],
                    &mut issues,
                );
            }
            if let Some(client) = check_object(object, "clientInfo", &["params"], &mut issues) {
                check_string(client, "name", &["params", "clientInfo"], &mut issues);
                check_string(client, "version", &["params", "clientInfo"], &mut issues);
                check_optional_string(client, "title", &["params", "clientInfo"], &mut issues);
            }
        }
        "tools/call" => {
            check_string(object, "name", &["params"], &mut issues);
            if let Some(value) = object.get("arguments") {
                if !value.is_object() {
                    issues.push(invalid_type_issue(
                        "record",
                        &["params", "arguments"],
                        received_type(Some(value)),
                    ));
                }
            }
        }
        "resources/read" => {
            check_string(object, "uri", &["params"], &mut issues);
        }
        "prompts/get" => {
            check_string(object, "name", &["params"], &mut issues);
        }
        "tools/list" | "resources/list" | "prompts/list" | "resources/templates/list" => {
            check_optional_string(object, "cursor", &["params"], &mut issues);
        }
        _ => {}
    }
    if issues.is_empty() {
        None
    } else {
        Some(validation_message(issues))
    }
}

/// Handles one client message and returns the response to send, if any.
pub(super) fn handle_message(
    server: &mut Server,
    transport: &mut Transport,
    message: Value,
) -> Option<Value> {
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let id = message.get("id").cloned();
    let raw_params = message.get("params");
    if raw_params.is_some_and(|value| !value.is_object()) {
        return None;
    }
    if id.is_some() {
        if let Some(issues) = validate_request_params(&method, raw_params) {
            return id.map(|id| {
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32603, "message": issues}
                })
            });
        }
    }
    let params = raw_params.cloned().unwrap_or(Value::Null);
    if method.is_empty() {
        return None;
    }
    match method.as_str() {
        "initialize" => {
            let roots = params
                .get("capabilities")
                .and_then(|capabilities| capabilities.get("roots"))
                .is_some();
            server.client_supports_roots = roots;
            id.map(|id| json!({"jsonrpc": "2.0", "id": id, "result": server.initialize_result()}))
        }
        "ping" => id.map(|id| json!({"jsonrpc": "2.0", "id": id, "result": {}})),
        "notifications/initialized" => None,
        "notifications/cancelled" => None,
        "notifications/roots/list_changed" => {
            if !server.pinned {
                server.roots_dirty = true;
            }
            None
        }
        "tools/list"
        | "tools/call"
        | "resources/list"
        | "resources/read"
        | "prompts/list"
        | "resources/templates/list"
        | "prompts/get" => {
            let id = id?;
            match server.ensure_roots(transport) {
                Ok(switched) => {
                    if switched {
                        transport.send_notification("notifications/tools/list_changed");
                        transport.send_notification("notifications/resources/list_changed");
                        transport.send_notification("notifications/prompts/list_changed");
                    }
                }
                Err(message) => {
                    let pending = std::mem::take(&mut server.pending_logs);
                    for entry in pending {
                        server.log(Some(transport), &entry);
                    }
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {"code": -32602, "message": format!("MCP error -32602: {message}")}
                    }));
                }
            }
            let pending = std::mem::take(&mut server.pending_logs);
            for entry in pending {
                server.log(Some(transport), &entry);
            }
            let result = match method.as_str() {
                "tools/list" => {
                    if server.workspace_file().is_some() {
                        tools::list_workspace_tools()
                    } else {
                        tools::list_tools(server.project())
                    }
                }
                "tools/call" => {
                    let name = params
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let arguments = match params.get("arguments") {
                        Some(Value::Object(map)) => map.clone(),
                        _ => Map::new(),
                    };
                    let outcome = if let Some(file) = server.workspace_file() {
                        tools::call_workspace_tool(file, name, &arguments)
                    } else {
                        tools::call_tool(server.project(), name, &arguments)
                    };
                    match outcome {
                        Ok(result) => result,
                        Err(tools::ToolFailure::Rpc(code, text)) => {
                            return Some(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {"code": code, "message": format!("MCP error {code}: {text}")}
                            }));
                        }
                        Err(tools::ToolFailure::Tool(result)) => {
                            return Some(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {"code": -32603, "message": result}
                            }))
                        }
                    }
                }
                "resources/list" => resources::list_resources(
                    server.project(),
                    &server.launch_root,
                    server.workspace_file(),
                ),
                "resources/read" => {
                    let uri = params
                        .get("uri")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    match resources::read_resource(server, uri) {
                        Ok(result) => result,
                        Err(message) => {
                            return Some(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": {"code": -32602, "message": format!("MCP error -32602: {message}")}
                            }));
                        }
                    }
                }
                "prompts/list" => json!({"prompts": []}),
                "prompts/get" => {
                    let name = params
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    return Some(json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": {
                            "code": -32602,
                            "message": format!("MCP error -32602: Prompt not found: {name}")
                        }
                    }));
                }
                _ => json!({"resourceTemplates": []}),
            };
            Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
        }
        _ => id.map(|id| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": "Method not found"}
            })
        }),
    }
}
