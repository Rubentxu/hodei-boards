//! MCP stdio transport contract tests: message flow, closing and signals.

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{json, Value};

use super::*;

#[test]
fn closing_stdin_ends_the_process_with_exit_code_zero() {
    let root = temporary("close");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    session.close_stdin();
    let status = session.child.wait().expect("wait for the server");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn stdout_carries_protocol_messages_only() {
    let root = temporary("stdout");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    session.request("tools/list", json!({}));
    session.close_stdin();
    for line in session
        .received()
        .iter()
        .filter(|line| !line.trim().is_empty())
    {
        assert!(
            serde_json::from_str::<Value>(line).is_ok(),
            "stdout must carry protocol messages only: {line}"
        );
    }
}

#[test]
fn a_termination_signal_ends_the_process_with_exit_code_zero() {
    let root = temporary("signal");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    let pid = session.child.id().to_string();
    let _ = Command::new("kill").arg("-TERM").arg(&pid).status();
    let status = session.child.wait().expect("wait for the server");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn protocol_errors_match_the_contract() {
    let root = temporary("protocol-errors");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();

    let unknown = session.request("unknown/method", json!({}));
    let error = unknown.get("error").expect("method error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32601));
    assert_eq!(
        error.get("message").and_then(Value::as_str),
        Some("Method not found")
    );

    let missing_name = session.request("tools/call", json!({"arguments": {}}));
    let error = missing_name.get("error").expect("params error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32603));
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default();
    assert!(message.contains("\"params\""), "{message}");
    assert!(message.contains("\"name\""), "{message}");
    assert!(
        message.contains("expected string, received undefined"),
        "{message}"
    );

    let bad_arguments = session.request(
        "tools/call",
        json!({"name": "task_list", "arguments": "bad"}),
    );
    let error = bad_arguments.get("error").expect("arguments error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32603));
    assert!(error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .contains("expected record, received string"));

    let missing_uri = session.request("resources/read", json!({}));
    let error = missing_uri.get("error").expect("uri error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32603));
    assert!(error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .contains("expected string, received undefined"));

    let unknown_uri = session.request("resources/read", json!({"uri": "backlog://nope"}));
    let error = unknown_uri.get("error").expect("resource error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32602));
    assert_eq!(
        error.get("message").and_then(Value::as_str),
        Some("MCP error -32602: Resource not found: backlog://nope")
    );

    let unknown_prompt = session.request("prompts/get", json!({"name": "nope"}));
    let error = unknown_prompt.get("error").expect("prompt error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32602));
    assert_eq!(
        error.get("message").and_then(Value::as_str),
        Some("MCP error -32602: Prompt not found: nope")
    );

    session.send(&json!({
        "jsonrpc": "2.0",
        "id": 999,
        "method": "tools/list",
        "params": "bad"
    }));
    let ping = session.request("ping", json!({}));
    assert_eq!(ping.get("result"), Some(&json!({})));
    assert!(
        !session
            .received()
            .iter()
            .any(|line| line.contains("\"id\":999")),
        "a request with non-object params must be ignored"
    );
}

#[test]
fn cancelling_a_pipelined_request_suppresses_its_response() {
    let root = temporary("cancel");
    let root = project(&root);
    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": "hdb17-test", "version": "1"}
        }
    });
    let call = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {"name": "task_list", "arguments": {}}
    });
    let ping = json!({"jsonrpc": "2.0", "id": 3, "method": "ping", "params": {}});

    let mut cancelled = Session::start(&root);
    cancelled.send_batch(&[
        initialize.clone(),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        call.clone(),
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": 2, "reason": "test"}
        }),
        ping.clone(),
    ]);
    let messages = cancelled.receive_until(3, Duration::from_secs(5));
    assert!(
        messages
            .iter()
            .any(|message| message.get("id") == Some(&json!(3))),
        "the session stays usable after cancelling"
    );
    assert!(
        !messages
            .iter()
            .any(|message| message.get("id") == Some(&json!(2))),
        "the cancelled request must not produce a response: {messages:?}"
    );

    let mut control = Session::start(&root);
    control.send_batch(&[
        initialize,
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        call,
        ping,
    ]);
    let messages = control.receive_until(3, Duration::from_secs(5));
    assert!(
        messages
            .iter()
            .any(|message| message.get("id") == Some(&json!(2))),
        "the control request must answer normally: {messages:?}"
    );
}

#[test]
fn closing_stdout_ends_the_server_with_exit_code_zero() {
    let root = temporary("stdout-close");
    let root = project(&root);
    let mut child = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .arg("mcp")
        .arg("start")
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the MCP server");
    let payload = [
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hdb17-test", "version": "1"}
            }
        }),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "ping", "params": {}}),
    ];
    {
        let stdin = child.stdin.as_mut().expect("stdin");
        let mut buffer = String::new();
        for message in &payload {
            buffer.push_str(&serde_json::to_string(message).expect("serialize"));
            buffer.push('\n');
        }
        stdin.write_all(buffer.as_bytes()).expect("write");
        stdin.flush().expect("flush");
    }
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).expect("read stdout");
        assert!(read > 0, "the server closed stdout before answering");
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message.get("id").and_then(Value::as_u64) == Some(2) {
            break;
        }
    }
    drop(reader);
    if let Some(stdin) = child.stdin.as_mut() {
        let _ =
            stdin.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\",\"params\":{}}\n");
        let _ = stdin.flush();
    }
    let status = child.wait().expect("wait for the server");
    assert_eq!(status.code(), Some(0));
}

#[test]
fn hangup_interrupt_and_pipe_end_the_process_with_exit_code_zero() {
    let root = temporary("signals-extra");
    let root = project(&root);
    for signal in ["INT", "HUP", "PIPE"] {
        let mut session = Session::start(&root);
        session.initialize();
        let pid = session.child.id().to_string();
        let _ = Command::new("kill")
            .arg(format!("-{signal}"))
            .arg(&pid)
            .status();
        let status = session.child.wait().expect("wait for the server");
        assert_eq!(status.code(), Some(0), "signal {signal}");
    }
}
