//! Transport journey: interruption and stdin EOF end the MCP server cleanly.
//!
//! The server is driven only through its public binary and stdio surface,
//! and every wait is bounded so a broken shutdown fails instead of hanging.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Minimal MCP client over stdio with bounded waits.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
}

impl Session {
    fn start(cwd: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
            .arg("mcp")
            .arg("start")
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the MCP server");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = child.stdout.take().expect("stdout");
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin: Some(stdin),
            lines,
        }
    }

    fn send(&mut self, payload: &Value) {
        let mut line = serde_json::to_string(payload).expect("serialize");
        line.push('\n');
        let stdin = self.stdin.as_mut().expect("an open session");
        stdin.write_all(line.as_bytes()).expect("write");
        stdin.flush().expect("flush");
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "no response for {method}");
            let line = self
                .lines
                .recv_timeout(remaining)
                .expect("a server message");
            let Ok(message) = serde_json::from_str::<Value>(&line) else {
                panic!("stdout must carry protocol messages only: {line}");
            };
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                return message;
            }
        }
    }

    fn initialize(&mut self) -> Value {
        let result = self.request(
            1,
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hdb198-test", "version": "1"}
            }),
        );
        self.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        result
    }

    fn close_stdin(&mut self) {
        self.stdin.take();
    }

    fn wait_bounded(&mut self) -> ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(status) = self.child.try_wait().expect("poll the server") {
                return status;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                panic!("the server did not end within the bound");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Writes a minimal project configuration and returns the project root.
fn project(directory: &Path) -> PathBuf {
    let backlog = directory.join("backlog");
    for folder in [
        "tasks",
        "drafts",
        "docs",
        "decisions",
        "milestones",
        "archive/tasks",
        "archive/drafts",
        "archive/docs",
        "archive/decisions",
        "archive/milestones",
    ] {
        std::fs::create_dir_all(backlog.join(folder)).expect("create project folder");
    }
    std::fs::write(
        backlog.join("config.yml"),
        "project_name: \"Contract\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    directory.to_path_buf()
}

/// Creates a temporary directory that is removed when it goes out of scope.
fn temporary(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "hodei-boards-mcp-transport-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("create temporary directory");
    base
}

#[test]
fn eof_after_initialize_and_ping_ends_with_exit_code_zero() {
    let root = project(&temporary("eof"));
    let mut session = Session::start(&root);
    let initialized = session.initialize();
    let result = initialized.get("result").expect("initialize result");
    assert_eq!(
        result.get("protocolVersion").and_then(Value::as_str),
        Some("2025-06-18")
    );
    let ping = session.request(2, "ping", json!({}));
    assert_eq!(ping.get("result"), Some(&json!({})));
    session.close_stdin();
    let status = session.wait_bounded();
    assert_eq!(status.code(), Some(0), "stdin EOF must end the server");
}

#[test]
fn immediate_eof_ends_with_exit_code_zero() {
    let root = project(&temporary("eof-immediate"));
    let mut session = Session::start(&root);
    session.close_stdin();
    let status = session.wait_bounded();
    assert_eq!(
        status.code(),
        Some(0),
        "immediate stdin EOF must end the server"
    );
}

#[test]
fn termination_and_interrupt_end_an_idle_server_with_exit_code_zero() {
    let root = project(&temporary("signals"));
    for signal in ["TERM", "INT"] {
        let mut session = Session::start(&root);
        session.initialize();
        let pid = session.child.id().to_string();
        let _ = Command::new("kill")
            .arg(format!("-{signal}"))
            .arg(&pid)
            .status();
        let status = session.wait_bounded();
        assert_eq!(
            status.code(),
            Some(0),
            "signal {signal} must end the server"
        );
    }
}
