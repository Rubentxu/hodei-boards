//! Daemon journeys (HDB-84 / DIST-DAE1) over real processes and a
//! real private Unix socket: on-demand start with owner-only
//! permissions while the direct CLI keeps working with the daemon
//! stopped, burst grouping, cursor recovery across a restart,
//! offline projects that never fetch, slow-project isolation,
//! latency and memory at rest and under load, Markdown observation,
//! and a user-service install that only an explicit action performs.
//! HDB-103 adds the metric separation check: periodic cycles with
//! no provider read cursors without counting recoveries.
//!
//! Split by responsibility (HDB-221): the shared fixtures
//! (process and socket plumbing) stay in this root module;
//! `socket` drives the start/stop cycle, the private socket and
//! notice batching over it, ping latency and memory, the explicit
//! service install and the help surface; `recovery` covers cursor
//! recovery across restarts, the DT-07 recovery metrics, offline
//! projects and slow-project isolation; `watch` covers Markdown
//! observation (grouping, overflow invalidation, unreadable
//! directories and dangling-symlink semantics). One Cargo target.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
}

fn source(account: &str, name: &str) -> String {
    hodei_hrn::Hrn::new("hodei", "boards", "global", account, "BacklogSource", name)
        .expect("source hrn")
        .canonical()
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).expect("metadata").mode() & 0o777
}

struct Fixture {
    base: PathBuf,
    runtime: PathBuf,
    state: PathBuf,
    socket: PathBuf,
    config_home: PathBuf,
    pid: std::cell::Cell<Option<u32>>,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |delta| delta.as_nanos());
        let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
        let base = std::env::temp_dir().join(format!(
            "hdb84-journey-{tag}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).expect("fixture base");
        let runtime = base.join("run");
        let socket = runtime.join("hodei-boards").join("daemon.sock");
        Self {
            state: base.join("state").join("daemon.db"),
            config_home: base.join("config"),
            socket,
            runtime,
            base,
            pid: std::cell::Cell::new(None),
        }
    }

    fn daemon_cli(&self, args: &[&str]) -> std::process::Output {
        let mut full: Vec<String> = vec!["daemon".to_string()];
        full.extend(args.iter().map(|arg| arg.to_string()));
        full.extend([
            "--runtime-dir".to_string(),
            self.runtime.display().to_string(),
            "--state".to_string(),
            self.state.display().to_string(),
        ]);
        binary().args(&full).output().expect("run daemon cli")
    }

    fn start(&self, extra: &[&str]) {
        let mut args = vec!["start"];
        args.extend_from_slice(extra);
        let output = self.daemon_cli(&args);
        assert!(
            output.status.success(),
            "daemon start failed: {} {:?}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(self.socket.exists(), "socket must exist after start");
        if let Ok(status) = self.status() {
            if let Some(pid) = status.get("pid").and_then(Value::as_u64) {
                self.pid.set(Some(pid as u32));
            }
        }
    }

    fn stop(&self) {
        let _ = self.daemon_cli(&["stop"]);
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.socket.exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        if self.socket.exists() {
            if let Some(pid) = self.pid.get() {
                let _ = Command::new("kill").arg(pid.to_string()).output();
            }
        }
    }

    fn status(&self) -> Result<Value, String> {
        let mut client = SocketClient::connect(&self.socket)?;
        client.call(&json!({ "op": "status" }))
    }

    fn client(&self) -> SocketClient {
        SocketClient::connect(&self.socket).expect("connect daemon socket")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop();
        let _ = fs::remove_dir_all(&self.base);
    }
}

struct SocketClient {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
}

impl SocketClient {
    fn connect(socket: &Path) -> Result<Self, String> {
        let stream = UnixStream::connect(socket).map_err(|error| error.to_string())?;
        stream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .map_err(|error| error.to_string())?;
        let writer = stream.try_clone().map_err(|error| error.to_string())?;
        Ok(Self {
            writer,
            reader: BufReader::new(stream),
        })
    }

    fn write_line(&mut self, value: &Value) {
        let mut line = value.to_string();
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .expect("write request");
        self.writer.flush().expect("flush request");
    }

    fn read_line(&mut self) -> Value {
        let mut line = String::new();
        let read = self.reader.read_line(&mut line).expect("read response");
        assert!(read > 0, "daemon closed the connection without answering");
        serde_json::from_str(line.trim()).expect("response is JSON")
    }

    fn call(&mut self, request: &Value) -> Result<Value, String> {
        self.write_line(request);
        Ok(self.read_line())
    }

    fn call_ok(&mut self, request: &Value) -> Value {
        let response = self.call(request).expect("daemon round trip");
        assert_eq!(
            response.get("ok"),
            Some(&Value::Bool(true)),
            "response: {response}"
        );
        response
    }
}

fn recover_request(
    account: &str,
    source_key: &str,
    revision_seq: u64,
    events: Vec<Value>,
) -> Value {
    json!({
        "op": "recover", "account": account, "source": source_key,
        "ref": "refs/heads/main", "revision_seq": revision_seq,
        "complete": true, "events": events,
    })
}

fn upsert(sequence: u64, item: &str, content: &str) -> Value {
    json!({ "sequence": sequence, "item": item, "content": content })
}

fn tombstone(sequence: u64, item: &str) -> Value {
    json!({ "sequence": sequence, "item": item, "tombstone": true })
}

#[path = "daemon_journey/recovery.rs"]
mod recovery;
#[path = "daemon_journey/socket.rs"]
mod socket;
#[path = "daemon_journey/watch.rs"]
mod watch;
