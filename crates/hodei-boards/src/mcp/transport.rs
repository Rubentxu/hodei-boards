//! Stdio transport: message framing over stdin and stdout.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Write};

use serde_json::{json, Value};

/// Message framing of the stdio transport.
pub(super) struct Transport {
    reader: BufReader<io::Stdin>,
    writer: io::Stdout,
    pub(super) queued: VecDeque<Value>,
}

impl Transport {
    pub(super) fn new() -> Self {
        Self {
            reader: BufReader::new(io::stdin()),
            writer: io::stdout(),
            queued: VecDeque::new(),
        }
    }

    pub(super) fn read_raw(&mut self) -> Option<Value> {
        let mut line = String::new();
        loop {
            line.clear();
            match self.reader.read_line(&mut line) {
                Ok(0) => return None,
                Ok(_) => {}
                Err(_) => return None,
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(trimmed) {
                Ok(value) => return Some(value),
                Err(error) => {
                    eprintln!("error: invalid JSON-RPC message: {error}");
                }
            }
        }
    }

    pub(super) fn read_message(&mut self) -> Option<Value> {
        if let Some(value) = self.queued.pop_front() {
            return Some(value);
        }
        self.read_raw()
    }

    /// Moves complete lines already buffered by the reader into the pending queue.
    pub(super) fn buffer_pending_messages(&mut self) {
        loop {
            let (line, consume_len) = {
                let buffer = self.reader.buffer();
                if buffer.is_empty() {
                    break;
                }
                let Some(position) = buffer.iter().position(|byte| *byte == b'\n') else {
                    break;
                };
                (
                    String::from_utf8_lossy(&buffer[..position])
                        .trim()
                        .to_string(),
                    position + 1,
                )
            };
            self.reader.consume(consume_len);
            if line.is_empty() {
                continue;
            }
            match serde_json::from_str::<Value>(&line) {
                Ok(value) => self.queued.push_back(value),
                Err(error) => eprintln!("error: invalid JSON-RPC message: {error}"),
            }
        }
    }

    /// Reports whether a queued cancellation notification targets a request ID.
    pub(super) fn has_cancellation_for(&self, id: &Value) -> bool {
        self.queued.iter().any(|message| {
            message.get("method").and_then(Value::as_str) == Some("notifications/cancelled")
                && message.pointer("/params/requestId") == Some(id)
        })
    }

    pub(super) fn send(&mut self, value: &Value) -> io::Result<()> {
        let mut line = serde_json::to_string(value).unwrap_or_else(|_| "{}".to_string());
        line.push('\n');
        self.writer.write_all(line.as_bytes())?;
        self.writer.flush()
    }

    pub(super) fn send_notification(&mut self, method: &str) {
        let _ = self.send(&json!({"jsonrpc": "2.0", "method": method}));
    }

    pub(super) fn send_logging(&mut self, message: &str) {
        let _ = self.send(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/message",
            "params": {"level": "info", "logger": "backlog", "data": message}
        }));
    }
}
