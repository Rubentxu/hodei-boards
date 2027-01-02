//! GitHub Issues interop end-to-end tests (HDB-377).
//!
//! The binary under test talks real HTTP to a local test server
//! that reproduces the GitHub REST subset the adapter uses
//! (list with `since`/pagination, get, create, patch). The server
//! is loopback only; the real GitHub service is NOT_RUN here and
//! is exercised by pointing `--api-base-url` (or
//! `HODEI_BOARDS_GITHUB_API_URL`) at it with no code change.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hodei_boards_backlog::mutate::{CreateTaskInput, EditTaskInput};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::Task;
use serde_json::{json, Map, Value};

const TOKEN: &str = "sentinel-token-xyz-377";
const REPO: &str = "o/r";

#[derive(Clone)]
struct ServerIssue {
    number: u64,
    title: String,
    body: String,
    state: String,
    labels: Vec<String>,
    html_url: String,
    updated_at: String,
    is_pr: bool,
    extra: Map<String, Value>,
}

struct ServerState {
    base_url: String,
    issues: Vec<ServerIssue>,
    next_number: u64,
    tick: u64,
    requests: Vec<String>,
    mutating_requests: usize,
    fail_writes: bool,
    fail_reads: bool,
    require_auth: bool,
    saw_auth: bool,
    last_since: Option<String>,
}

struct TestServer {
    base_url: String,
    state: Arc<Mutex<ServerState>>,
}

impl TestServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let port = listener.local_addr().expect("server addr").port();
        let base_url = format!("http://127.0.0.1:{port}");
        let state = Arc::new(Mutex::new(ServerState {
            base_url: base_url.clone(),
            issues: Vec::new(),
            next_number: 1,
            tick: 0,
            requests: Vec::new(),
            mutating_requests: 0,
            fail_writes: false,
            fail_reads: false,
            require_auth: false,
            saw_auth: false,
            last_since: None,
        }));
        let shared = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let shared = shared.clone();
                handle_connection(stream, shared);
            }
        });
        Self { base_url, state }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ServerState> {
        self.state.lock().expect("server state")
    }

    fn tick_stamp(state: &mut ServerState) -> String {
        state.tick += 1;
        let tick = state.tick;
        format!(
            "2027-01-01T{:02}:{:02}:{:02}Z",
            (tick / 3600) % 24,
            (tick / 60) % 60,
            tick % 60
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn add_issue(
        &self,
        title: &str,
        body: &str,
        state: &str,
        labels: &[&str],
        updated_at: &str,
        is_pr: bool,
        extra: Map<String, Value>,
    ) -> u64 {
        let mut guard = self.lock();
        let number = guard.next_number;
        guard.next_number += 1;
        let html_url = format!("{}/o/r/issues/{number}", guard.base_url);
        guard.issues.push(ServerIssue {
            number,
            title: title.to_string(),
            body: body.to_string(),
            state: state.to_string(),
            labels: labels.iter().map(ToString::to_string).collect(),
            html_url,
            updated_at: updated_at.to_string(),
            is_pr,
            extra,
        });
        number
    }

    fn edit_issue(
        &self,
        number: u64,
        title: Option<&str>,
        body: Option<&str>,
        state: Option<&str>,
    ) {
        let mut guard = self.lock();
        let stamp = Self::tick_stamp(&mut guard);
        let issue = guard
            .issues
            .iter_mut()
            .find(|issue| issue.number == number)
            .expect("issue exists");
        if let Some(title) = title {
            issue.title = title.to_string();
        }
        if let Some(body) = body {
            issue.body = body.to_string();
        }
        if let Some(state) = state {
            issue.state = state.to_string();
        }
        issue.updated_at = stamp;
    }

    fn set_extra(&self, number: u64, key: &str, value: Value) {
        let mut guard = self.lock();
        let issue = guard
            .issues
            .iter_mut()
            .find(|issue| issue.number == number)
            .expect("issue exists");
        issue.extra.insert(key.to_string(), value);
    }

    fn issue(&self, number: u64) -> ServerIssue {
        self.lock()
            .issues
            .iter()
            .find(|issue| issue.number == number)
            .expect("issue exists")
            .clone()
    }

    fn issue_count(&self) -> usize {
        self.lock()
            .issues
            .iter()
            .filter(|issue| !issue.is_pr)
            .count()
    }

    fn mutating_requests(&self) -> usize {
        self.lock().mutating_requests
    }

    fn request_count(&self) -> usize {
        self.lock().requests.len()
    }

    fn requests(&self) -> Vec<String> {
        self.lock().requests.clone()
    }

    fn last_since(&self) -> Option<String> {
        self.lock().last_since.clone()
    }

    fn clear_last_since(&self) {
        self.lock().last_since = None;
    }

    fn saw_auth(&self) -> bool {
        self.lock().saw_auth
    }

    fn set_fail_writes(&self, value: bool) {
        self.lock().fail_writes = value;
    }

    fn set_fail_reads(&self, value: bool) {
        self.lock().fail_reads = value;
    }

    fn set_require_auth(&self, value: bool) {
        self.lock().require_auth = value;
    }
}

fn issue_to_json(issue: &ServerIssue) -> Value {
    let mut object = Map::new();
    object.insert("number".to_string(), json!(issue.number));
    object.insert("title".to_string(), json!(issue.title));
    object.insert("body".to_string(), json!(issue.body));
    object.insert("state".to_string(), json!(issue.state));
    object.insert(
        "labels".to_string(),
        Value::Array(
            issue
                .labels
                .iter()
                .map(|label| json!({"name": label}))
                .collect(),
        ),
    );
    object.insert("html_url".to_string(), json!(issue.html_url));
    object.insert("updated_at".to_string(), json!(issue.updated_at));
    object.insert("id".to_string(), json!(10_000 + issue.number));
    object.insert("node_id".to_string(), json!(format!("I_{}", issue.number)));
    if issue.is_pr {
        object.insert("pull_request".to_string(), json!({}));
    }
    for (key, value) in &issue.extra {
        object.insert(key.clone(), value.clone());
    }
    Value::Object(object)
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or("zz");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => decoded.push(byte),
                    Err(_) => decoded.push(b'%'),
                }
                index += 3;
            }
            b'+' => {
                decoded.push(b' ');
                index += 1;
            }
            byte => {
                decoded.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).to_string()
}

fn query_params(query: &str) -> BTreeMap<String, String> {
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (percent_decode(key), percent_decode(value)))
        .collect()
}

fn read_request(stream: &mut TcpStream) -> Option<(String, String, Value)> {
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    let mut buffer: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(header_end) = find_bytes(&buffer, b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&buffer[..header_end]).to_string();
            let content_length = headers
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse::<usize>().ok())
                        .flatten()
                })
                .unwrap_or(0);
            if buffer.len() >= header_end + 4 + content_length {
                return Some(split_request(&buffer, header_end, content_length));
            }
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => buffer.extend_from_slice(&chunk[..count]),
            Err(_) => break,
        }
    }
    let header_end = find_bytes(&buffer, b"\r\n\r\n")?;
    let content_length = buffer.len().saturating_sub(header_end + 4);
    Some(split_request(&buffer, header_end, content_length))
}

fn split_request(
    buffer: &[u8],
    header_end: usize,
    content_length: usize,
) -> (String, String, Value) {
    let headers = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = headers.lines();
    let first = lines.next().unwrap_or_default().to_string();
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    let body_bytes = &buffer[header_end + 4..(header_end + 4 + content_length).min(buffer.len())];
    let body: Value = if body_bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(body_bytes).unwrap_or(Value::Null)
    };
    let authorization = headers
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("authorization")
                .then(|| value.trim().to_string())
        })
        .unwrap_or_default();
    (method, format!("{path}\n{authorization}"), body)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn write_response(stream: &mut TcpStream, status: u16, body: &Value) {
    let text = body.to_string();
    let reason = match status {
        200 => "OK",
        201 => "Created",
        401 => "Unauthorized",
        404 => "Not Found",
        422 => "Unprocessable Entity",
        _ => "Internal Server Error",
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
        text.len()
    );
    let _ = stream.flush();
}

fn validation_error(field: &str, code: &str) -> Value {
    json!({
        "message": "Validation Failed",
        "errors": [{"resource": "Issue", "field": field, "code": code}]
    })
}

fn handle_connection(mut stream: TcpStream, state: Arc<Mutex<ServerState>>) {
    let Some((method, path_and_auth, body)) = read_request(&mut stream) else {
        return;
    };
    let (path, authorization) = path_and_auth
        .split_once('\n')
        .unwrap_or((&path_and_auth, ""));
    let mut guard = state.lock().expect("server state");
    guard.requests.push(format!("{method} {path}"));
    if authorization == format!("Bearer {TOKEN}") {
        guard.saw_auth = true;
    }
    if guard.require_auth && authorization != format!("Bearer {TOKEN}") {
        write_response(&mut stream, 401, &json!({"message": "Bad credentials"}));
        return;
    }
    let is_write = method == "POST" || method == "PATCH";
    if is_write {
        guard.mutating_requests += 1;
    }
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    let params = query_params(query);
    let segments: Vec<&str> = route.split('/').filter(|part| !part.is_empty()).collect();
    // ["repos", owner, repo, "issues"] or [..., "issues", number]
    let issues_at = segments.iter().position(|part| *part == "issues");
    let Some(issues_at) = issues_at else {
        write_response(&mut stream, 404, &json!({"message": "Not Found"}));
        return;
    };
    let number: Option<u64> = segments
        .get(issues_at + 1)
        .and_then(|text| text.parse().ok());
    match (method.as_str(), number) {
        ("GET", None) => {
            if guard.fail_reads {
                write_response(&mut stream, 500, &json!({"message": "boom-read"}));
                return;
            }
            let since = params.get("since").cloned();
            guard.last_since.clone_from(&since);
            let mut matching: Vec<ServerIssue> = guard
                .issues
                .iter()
                .filter(|issue| match &since {
                    Some(cursor) => issue.updated_at.as_str() >= cursor.as_str(),
                    None => true,
                })
                .cloned()
                .collect();
            matching.sort_by(|left, right| {
                left.updated_at
                    .cmp(&right.updated_at)
                    .then(left.number.cmp(&right.number))
            });
            let page: usize = params
                .get("page")
                .and_then(|text| text.parse().ok())
                .unwrap_or(1);
            let per_page: usize = params
                .get("per_page")
                .and_then(|text| text.parse().ok())
                .unwrap_or(100);
            let start = (page.saturating_sub(1)) * per_page;
            let slice: Vec<Value> = matching
                .iter()
                .skip(start)
                .take(per_page)
                .map(issue_to_json)
                .collect();
            write_response(&mut stream, 200, &Value::Array(slice));
        }
        ("GET", Some(number)) => {
            if guard.fail_reads {
                write_response(&mut stream, 500, &json!({"message": "boom-read"}));
                return;
            }
            match guard.issues.iter().find(|issue| issue.number == number) {
                Some(issue) => {
                    let value = issue_to_json(issue);
                    write_response(&mut stream, 200, &value);
                }
                None => write_response(&mut stream, 404, &json!({"message": "Not Found"})),
            }
        }
        ("POST", None) => {
            if guard.fail_writes {
                write_response(&mut stream, 500, &json!({"message": "boom-write"}));
                return;
            }
            // GitHub rejects a missing or blank title with 422, and
            // a state outside open/closed when one is sent.
            let title = body.get("title").and_then(Value::as_str);
            if title.is_none_or(|text| text.trim().is_empty()) {
                write_response(
                    &mut stream,
                    422,
                    &validation_error("title", "missing_field"),
                );
                return;
            }
            if let Some(state) = body.get("state") {
                if !matches!(state.as_str(), Some("open" | "closed")) {
                    write_response(&mut stream, 422, &validation_error("state", "invalid"));
                    return;
                }
            }
            let number = guard.next_number;
            guard.next_number += 1;
            let stamp = TestServer::tick_stamp(&mut guard);
            let labels: Vec<String> = body
                .get("labels")
                .and_then(Value::as_array)
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(|entry| entry.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let issue = ServerIssue {
                number,
                title: body
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                body: body
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                state: "open".to_string(),
                labels,
                html_url: format!("{}/o/r/issues/{number}", guard.base_url),
                updated_at: stamp,
                is_pr: false,
                extra: Map::new(),
            };
            let value = issue_to_json(&issue);
            guard.issues.push(issue);
            write_response(&mut stream, 201, &value);
        }
        ("PATCH", Some(number)) => {
            if guard.fail_writes {
                write_response(&mut stream, 500, &json!({"message": "boom-write"}));
                return;
            }
            let stamp = TestServer::tick_stamp(&mut guard);
            let Some(issue) = guard.issues.iter_mut().find(|issue| issue.number == number) else {
                write_response(&mut stream, 404, &json!({"message": "Not Found"}));
                return;
            };
            // Same validation as create, applied before any field
            // of the stored issue changes: a present title must be
            // non-blank and a present state must be open or closed.
            if body.get("title").is_some()
                && body
                    .get("title")
                    .and_then(Value::as_str)
                    .is_none_or(|text| text.trim().is_empty())
            {
                write_response(
                    &mut stream,
                    422,
                    &validation_error("title", "missing_field"),
                );
                return;
            }
            if let Some(state) = body.get("state") {
                if !matches!(state.as_str(), Some("open" | "closed")) {
                    write_response(&mut stream, 422, &validation_error("state", "invalid"));
                    return;
                }
            }
            if let Some(title) = body.get("title").and_then(Value::as_str) {
                issue.title = title.to_string();
            }
            if let Some(text) = body.get("body").and_then(Value::as_str) {
                issue.body = text.to_string();
            }
            if let Some(state) = body.get("state").and_then(Value::as_str) {
                issue.state = state.to_string();
            }
            if let Some(entries) = body.get("labels").and_then(Value::as_array) {
                issue.labels = entries
                    .iter()
                    .filter_map(|entry| entry.as_str().map(ToString::to_string))
                    .collect();
            }
            issue.updated_at = stamp;
            let value = issue_to_json(issue);
            write_response(&mut stream, 200, &value);
        }
        _ => write_response(&mut stream, 404, &json!({"message": "Not Found"})),
    }
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn temp_project(name: &str) -> PathBuf {
    let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
    let base = std::env::temp_dir().join(format!(
        "hodei-boards-interop-{name}-{}-{unique}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    let backlog = base.join("backlog");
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
        "project_name: \"Interop\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    base
}

fn run_bin(
    project: &Path,
    server: Option<&TestServer>,
    token: Option<&str>,
    args: &[&str],
) -> Output {
    run_bin_with_env(project, server, token, &[], args)
}

fn run_bin_with_env(
    project: &Path,
    server: Option<&TestServer>,
    token: Option<&str>,
    extra_env: &[(&str, &str)],
    args: &[&str],
) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .current_dir(project)
        .env("NO_COLOR", "1")
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE")
        .env_remove("HODEI_BOARDS_GITHUB_TOKEN")
        .env_remove("HODEI_BOARDS_GITHUB_TOKEN_FILE")
        .env_remove("GITHUB_TOKEN")
        .env_remove("HODEI_BOARDS_GITHUB_REPO")
        .env_remove("HODEI_BOARDS_GITHUB_CA")
        .args(args);
    if let Some(server) = server {
        command.env("HODEI_BOARDS_GITHUB_API_URL", &server.base_url);
    }
    if let Some(token) = token {
        command.env("HODEI_BOARDS_GITHUB_TOKEN", token);
    }
    for (key, value) in extra_env {
        command.env(key, value);
    }
    command.output().expect("run hodei-boards")
}

fn combined(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn interop_args<'a>(verb: &'a str, direction: &'a str, extra: &'a [&'a str]) -> Vec<&'a str> {
    let mut args = vec![
        "interop",
        "github",
        verb,
        "--repo",
        REPO,
        "--direction",
        direction,
    ];
    args.extend(extra.iter().copied());
    args
}

fn load_tasks(project: &Path) -> Vec<Task> {
    let context = ProjectContext::open(project).expect("open project");
    hodei_boards_backlog::task::load_all_tasks(&context).expect("load tasks")
}

fn create_task_direct(project: &Path, title: &str, body: &str, labels: &[&str]) -> String {
    let context = ProjectContext::open(project).expect("open project");
    let input = CreateTaskInput {
        title: title.to_string(),
        description: Some(body.to_string()),
        labels: labels.iter().map(ToString::to_string).collect(),
        ..CreateTaskInput::default()
    };
    hodei_boards_backlog::mutate::create_task(&context, input)
        .map(|mutated| mutated.task.id)
        .expect("create task")
}

fn edit_task_direct(project: &Path, task_id: &str, input: EditTaskInput) {
    let context = ProjectContext::open(project).expect("open project");
    hodei_boards_backlog::mutate::edit_task(&context, task_id, input).expect("edit task");
}

fn task_files(project: &Path) -> Vec<PathBuf> {
    let dir = project.join("backlog").join("tasks");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
}

fn state_file(project: &Path) -> PathBuf {
    project.join("backlog").join(".interop").join("github.json")
}

fn read_state(project: &Path) -> Value {
    let text = std::fs::read_to_string(state_file(project)).expect("state file exists");
    serde_json::from_str(&text).expect("state parses")
}

fn assert_no_secret(project: &Path, outputs: &[String]) {
    for output in outputs {
        assert!(
            !output.contains(TOKEN),
            "token leaked into output: {output}"
        );
    }
    fn walk(dir: &Path, offenders: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, offenders);
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                if text.contains(TOKEN) {
                    offenders.push(path);
                }
            }
        }
    }
    let mut offenders = Vec::new();
    walk(project, &mut offenders);
    assert!(
        offenders.is_empty(),
        "token leaked into files {offenders:?}"
    );
}

fn extra_map(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.clone()))
        .collect()
}

/// Sends one raw HTTP request to the loopback mock and returns the
/// status code, for exercising mock-side validation the adapter
/// itself never triggers with its own payloads.
fn raw_status(server: &TestServer, method: &str, path: &str, body: &Value) -> u16 {
    let authority = server
        .base_url
        .strip_prefix("http://")
        .expect("loopback http base");
    let mut stream = TcpStream::connect(authority).expect("connect raw request");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set raw read timeout");
    let payload = body.to_string();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nhost: {authority}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{payload}",
        payload.len()
    );
    stream
        .write_all(request.as_bytes())
        .expect("write raw request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read raw response");
    response
        .split_whitespace()
        .nth(1)
        .and_then(|text| text.parse().ok())
        .expect("raw response status line")
}

#[test]
fn import_preview_writes_nothing_and_skips_pull_requests() {
    let server = TestServer::start();
    server.add_issue(
        "First",
        "body one",
        "open",
        &["bug"],
        "2027-01-01T00:00:10Z",
        false,
        extra_map(&[]),
    );
    server.add_issue(
        "Older closed",
        "body two",
        "closed",
        &[],
        "2027-01-01T00:00:20Z",
        false,
        extra_map(&[]),
    );
    server.add_issue(
        "A pull request",
        "pr body",
        "open",
        &[],
        "2027-01-01T00:00:30Z",
        true,
        extra_map(&[]),
    );
    let project = temp_project("preview");
    let output = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("preview", "import", &[]),
    );
    assert!(
        output.status.success(),
        "preview failed: {}",
        combined(&output)
    );
    let text = combined(&output);
    assert!(
        text.contains("create_local"),
        "plan missing create_local: {text}"
    );
    assert!(
        text.contains("#1") && text.contains("#2"),
        "plan missing issues: {text}"
    );
    assert!(
        !text.contains("#3"),
        "pull request leaked into plan: {text}"
    );
    assert_eq!(server.mutating_requests(), 0, "preview wrote remotely");
    assert!(
        server
            .requests()
            .iter()
            .all(|request| request.starts_with("GET")),
        "preview used non-GET: {:?}",
        server.requests()
    );
    assert!(task_files(&project).is_empty(), "preview wrote tasks");
    assert!(!state_file(&project).exists(), "preview wrote state");
    assert_no_secret(&project, &[text]);
}

#[test]
fn import_apply_creates_tasks_and_is_idempotent() {
    let server = TestServer::start();
    server.add_issue(
        "Parser crash",
        "Steps:\n\n- open file\n- boom",
        "open",
        &["bug", "docs"],
        "2027-01-01T00:00:10Z",
        false,
        extra_map(&[
            ("milestone", json!({"title": "M1"})),
            ("x_custom", json!(42)),
        ]),
    );
    server.add_issue(
        "Already done",
        "finished work",
        "closed",
        &[],
        "2027-01-01T00:00:20Z",
        false,
        extra_map(&[]),
    );
    let project = temp_project("import-idem");

    let first = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "import", &[]),
    );
    assert!(
        first.status.success(),
        "import failed: {}",
        combined(&first)
    );
    assert_eq!(task_files(&project).len(), 2, "expected two imported tasks");
    let tasks = load_tasks(&project);
    let crashed = tasks
        .iter()
        .find(|task| task.title == "Parser crash")
        .expect("imported task");
    assert!(
        crashed.description.contains("- open file"),
        "body not preserved: {}",
        crashed.description
    );
    assert_eq!(crashed.labels, vec!["bug".to_string(), "docs".to_string()]);
    assert!(
        crashed
            .references
            .iter()
            .any(|reference| reference.contains("/o/r/issues/1")),
        "stable reference missing: {:?}",
        crashed.references
    );
    let done = tasks
        .iter()
        .find(|task| task.title == "Already done")
        .expect("closed task");
    assert_eq!(done.status, "Done");
    let state = read_state(&project);
    assert_eq!(state["cursor"], json!("2027-01-01T00:00:20Z"));
    assert_eq!(state["links"].as_object().expect("links").len(), 2);
    let link = tasks
        .iter()
        .map(|task| {
            state["links"]
                .as_object()
                .expect("links")
                .values()
                .find(|link| link["task_id"] == json!(task.id))
        })
        .find_map(|found| found)
        .expect("link for crashed")
        .clone();
    assert_eq!(link["unmapped"]["milestone"]["title"], json!("M1"));
    assert_eq!(link["unmapped"]["x_custom"], json!(42));

    let second = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "import", &["--full"]),
    );
    assert!(
        second.status.success(),
        "second import failed: {}",
        combined(&second)
    );
    assert!(
        combined(&second).contains("skip"),
        "second import should skip: {}",
        combined(&second)
    );
    assert_eq!(task_files(&project).len(), 2, "re-import duplicated a task");
    assert_eq!(server.issue_count(), 2);
    assert_eq!(server.mutating_requests(), 0);

    // Losing the state file must not duplicate either: tasks carry
    // the stable issue URL and the link is adopted by convergence.
    std::fs::remove_file(state_file(&project)).expect("remove state");
    let third = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "import", &["--full"]),
    );
    assert!(
        third.status.success(),
        "third import failed: {}",
        combined(&third)
    );
    assert_eq!(
        task_files(&project).len(),
        2,
        "stateless re-import duplicated a task"
    );
    assert_no_secret(
        &project,
        &[combined(&first), combined(&second), combined(&third)],
    );
}

#[test]
fn import_update_preserves_unmapped_local_fields() {
    let server = TestServer::start();
    let number = server.add_issue(
        "Original title",
        "original body",
        "open",
        &["bug"],
        "2027-01-01T00:00:10Z",
        false,
        extra_map(&[("milestone", json!({"title": "M1"}))]),
    );
    let project = temp_project("import-update");
    let anchor = create_task_direct(&project, "Anchor task", "anchor", &[]);
    let imported = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "import", &[]),
    );
    assert!(imported.status.success(), "{}", combined(&imported));
    let task_id = load_tasks(&project)
        .iter()
        .find(|task| task.title == "Original title")
        .expect("imported")
        .id
        .clone();
    // A local-only field (a dependency) that the mapping never touches.
    edit_task_direct(
        &project,
        &task_id,
        EditTaskInput {
            add_dependencies: vec![anchor.clone()],
            ..EditTaskInput::default()
        },
    );
    server.edit_issue(number, Some("Remote new title"), None, None);
    server.set_extra(number, "milestone", json!({"title": "M2"}));
    let updated = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "import", &["--full"]),
    );
    assert!(updated.status.success(), "{}", combined(&updated));
    assert!(
        combined(&updated).contains("update_local"),
        "{}",
        combined(&updated)
    );
    let tasks = load_tasks(&project);
    let task = tasks
        .iter()
        .find(|task| task.id == task_id)
        .expect("task survives");
    assert_eq!(task.title, "Remote new title");
    assert_eq!(task.dependencies, vec![anchor], "local dependency was lost");
    assert_eq!(task.labels, vec!["bug".to_string()]);
    let state = read_state(&project);
    let link = state["links"]
        .as_object()
        .expect("links")
        .values()
        .next()
        .expect("one link");
    assert_eq!(
        link["unmapped"]["milestone"]["title"],
        json!("M2"),
        "unmapped remote field not refreshed"
    );
}

#[test]
fn import_conflict_retains_candidate_and_keeps_cursor() {
    let server = TestServer::start();
    let number = server.add_issue(
        "Base title",
        "base body",
        "open",
        &[],
        "2027-01-01T00:00:10Z",
        false,
        extra_map(&[]),
    );
    let project = temp_project("import-conflict");
    let first = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "import", &[]),
    );
    assert!(first.status.success(), "{}", combined(&first));
    let task_id = load_tasks(&project)[0].id.clone();
    edit_task_direct(
        &project,
        &task_id,
        EditTaskInput {
            title: Some("Local title".to_string()),
            ..EditTaskInput::default()
        },
    );
    server.edit_issue(number, Some("Remote title"), None, None);
    let conflicted = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "import", &["--full"]),
    );
    assert_eq!(
        conflicted.status.code(),
        Some(1),
        "{}",
        combined(&conflicted)
    );
    assert!(
        combined(&conflicted).contains("INTEROP_CONFLICT"),
        "{}",
        combined(&conflicted)
    );
    assert!(
        combined(&conflicted).contains("conflict"),
        "{}",
        combined(&conflicted)
    );
    let tasks = load_tasks(&project);
    assert_eq!(
        tasks[0].title, "Local title",
        "conflict overwrote the local task"
    );
    let state = read_state(&project);
    assert_eq!(
        state["cursor"],
        json!("2027-01-01T00:00:10Z"),
        "conflict advanced the cursor"
    );
    let pending = state["pending"].as_array().expect("pending");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["code"], json!("INTEROP_CONFLICT"));
    assert_eq!(
        pending[0]["payload"]["title"],
        json!("Remote title"),
        "candidate not retained"
    );
    assert_no_secret(&project, &[combined(&first), combined(&conflicted)]);
}

#[test]
fn export_apply_creates_then_updates_issue_idempotently() {
    let server = TestServer::start();
    let project = temp_project("export-basic");
    let task_id = create_task_direct(&project, "Export me", "export body", &["feature"]);
    let extra = ["--task", task_id.as_str()];
    let args = interop_args("apply", "export", &extra);
    let first = run_bin(&project, Some(&server), Some(TOKEN), &args);
    assert!(first.status.success(), "{}", combined(&first));
    assert_eq!(server.issue_count(), 1);
    let created = server.issue(1);
    assert_eq!(created.title, "Export me");
    assert_eq!(created.body, "export body");
    assert_eq!(created.labels, vec!["feature".to_string()]);
    let tasks = load_tasks(&project);
    let task = tasks.iter().find(|task| task.id == task_id).expect("task");
    assert!(
        task.references
            .iter()
            .any(|reference| reference.contains("/o/r/issues/1")),
        "export did not stamp the stable reference: {:?}",
        task.references
    );

    let second = run_bin(&project, Some(&server), Some(TOKEN), &args);
    assert!(second.status.success(), "{}", combined(&second));
    assert!(combined(&second).contains("skip"), "{}", combined(&second));
    assert_eq!(
        server.mutating_requests(),
        1,
        "idempotent export wrote again"
    );
    assert_eq!(server.issue_count(), 1);

    // An unmapped remote field survives a later mapped update.
    server.set_extra(1, "assignees", json!([{"login": "ana"}]));
    edit_task_direct(
        &project,
        &task_id,
        EditTaskInput {
            title: Some("Export me v2".to_string()),
            ..EditTaskInput::default()
        },
    );
    let third = run_bin(&project, Some(&server), Some(TOKEN), &args);
    assert!(third.status.success(), "{}", combined(&third));
    assert!(
        combined(&third).contains("update_remote"),
        "{}",
        combined(&third)
    );
    let updated = server.issue(1);
    assert_eq!(updated.title, "Export me v2");
    assert_eq!(
        updated.extra["assignees"],
        json!([{"login": "ana"}]),
        "unmapped remote field lost"
    );
    assert_eq!(server.mutating_requests(), 2);
    assert_no_secret(
        &project,
        &[combined(&first), combined(&second), combined(&third)],
    );
}

#[test]
fn export_conflict_does_not_write_remote() {
    let server = TestServer::start();
    let project = temp_project("export-conflict");
    let task_id = create_task_direct(&project, "Base export", "body", &[]);
    let extra = ["--task", task_id.as_str()];
    let args = interop_args("apply", "export", &extra);
    let first = run_bin(&project, Some(&server), Some(TOKEN), &args);
    assert!(first.status.success(), "{}", combined(&first));
    let mutations_before = server.mutating_requests();
    edit_task_direct(
        &project,
        &task_id,
        EditTaskInput {
            title: Some("Local candidate".to_string()),
            ..EditTaskInput::default()
        },
    );
    server.edit_issue(1, Some("Remote winner"), None, None);
    let conflicted = run_bin(&project, Some(&server), Some(TOKEN), &args);
    assert_eq!(
        conflicted.status.code(),
        Some(1),
        "{}",
        combined(&conflicted)
    );
    assert!(
        combined(&conflicted).contains("INTEROP_CONFLICT"),
        "{}",
        combined(&conflicted)
    );
    assert_eq!(
        server.issue(1).title,
        "Remote winner",
        "conflict overwrote the remote issue"
    );
    assert_eq!(
        server.mutating_requests(),
        mutations_before,
        "conflict wrote remotely"
    );
    let state = read_state(&project);
    let pending = state["pending"].as_array().expect("pending");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["direction"], json!("export"));
    assert_eq!(pending[0]["payload"]["title"], json!("Local candidate"));
}

#[test]
fn export_apply_without_credential_makes_no_remote_calls() {
    let server = TestServer::start();
    let project = temp_project("export-nocred");
    let task_id = create_task_direct(&project, "Needs credential", "body", &[]);
    let output = run_bin(
        &project,
        Some(&server),
        None,
        &interop_args("apply", "export", &["--task", task_id.as_str()]),
    );
    assert_eq!(output.status.code(), Some(1), "{}", combined(&output));
    assert!(
        combined(&output).contains("INTEROP_CREDENTIAL_REQUIRED"),
        "{}",
        combined(&output)
    );
    assert_eq!(
        server.request_count(),
        0,
        "credential-less export contacted the remote"
    );
    assert_eq!(server.issue_count(), 0);
}

#[test]
fn api_failure_is_typed_unapplied_and_retryable() {
    let server = TestServer::start();
    let project = temp_project("export-apifail");
    let task_id = create_task_direct(&project, "Fragile export", "body", &[]);
    let extra = ["--task", task_id.as_str()];
    let args = interop_args("apply", "export", &extra);
    server.set_fail_writes(true);
    let failed = run_bin(&project, Some(&server), Some(TOKEN), &args);
    assert_eq!(failed.status.code(), Some(1), "{}", combined(&failed));
    assert!(
        combined(&failed).contains("INTEROP_API_ERROR"),
        "{}",
        combined(&failed)
    );
    assert_eq!(server.issue_count(), 0, "failed write created an issue");
    let tasks = load_tasks(&project);
    assert!(
        !tasks[0]
            .references
            .iter()
            .any(|reference| reference.contains("/issues/")),
        "failed export stamped a reference"
    );
    let state = read_state(&project);
    let pending = state["pending"].as_array().expect("pending retained");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["payload"]["title"], json!("Fragile export"));

    server.set_fail_writes(false);
    let retried = run_bin(&project, Some(&server), Some(TOKEN), &args);
    assert!(retried.status.success(), "{}", combined(&retried));
    assert_eq!(server.issue_count(), 1, "retry duplicated the issue");

    // Read failures are typed too and import nothing.
    let project2 = temp_project("import-readfail");
    server.set_fail_reads(true);
    let read_failed = run_bin(
        &project2,
        Some(&server),
        Some(TOKEN),
        &interop_args("preview", "import", &[]),
    );
    assert_eq!(
        read_failed.status.code(),
        Some(1),
        "{}",
        combined(&read_failed)
    );
    assert!(
        combined(&read_failed).contains("INTEROP_API_ERROR"),
        "{}",
        combined(&read_failed)
    );
    assert!(task_files(&project2).is_empty());
    server.set_fail_reads(false);
}

#[test]
fn bidirectional_cycle_and_status_mapping() {
    let server = TestServer::start();
    let number = server.add_issue(
        "Cycle one",
        "v1 body",
        "open",
        &[],
        "2027-01-01T00:00:10Z",
        false,
        extra_map(&[]),
    );
    let project = temp_project("cycle");
    let imported = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "import", &[]),
    );
    assert!(imported.status.success(), "{}", combined(&imported));
    let task_id = load_tasks(&project)[0].id.clone();

    edit_task_direct(
        &project,
        &task_id,
        EditTaskInput {
            description: Some("v2 body from local".to_string()),
            ..EditTaskInput::default()
        },
    );
    let exported = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "export", &["--task", task_id.as_str()]),
    );
    assert!(exported.status.success(), "{}", combined(&exported));
    assert_eq!(server.issue(number).body, "v2 body from local");

    server.edit_issue(number, None, Some("v3 body from remote"), None);
    let reimported = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "import", &["--full"]),
    );
    assert!(reimported.status.success(), "{}", combined(&reimported));
    let tasks = load_tasks(&project);
    assert!(
        tasks[0].description.contains("v3 body from remote"),
        "remote body was not imported: {:?}",
        tasks[0].description
    );

    // Closed maps to the terminal status and back to open.
    let closed_number = server.add_issue(
        "Closed cycle",
        "done body",
        "closed",
        &[],
        "2027-01-01T00:01:00Z",
        false,
        extra_map(&[]),
    );
    let imported_closed = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "import", &["--full"]),
    );
    assert!(
        imported_closed.status.success(),
        "{}",
        combined(&imported_closed)
    );
    let tasks = load_tasks(&project);
    let closed_task = tasks
        .iter()
        .find(|task| task.title == "Closed cycle")
        .cloned()
        .expect("closed issue imported");
    assert_eq!(closed_task.status, "Done");
    edit_task_direct(
        &project,
        &closed_task.id,
        EditTaskInput {
            status: Some("To Do".to_string()),
            ..EditTaskInput::default()
        },
    );
    let reopened = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "export", &["--task", closed_task.id.as_str()]),
    );
    assert!(reopened.status.success(), "{}", combined(&reopened));
    assert_eq!(server.issue(closed_number).state, "open");
}

#[test]
fn help_and_usage_contact_nothing() {
    let server = TestServer::start();
    let project = temp_project("help");
    let help = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &["interop", "github", "--help"],
    );
    assert!(help.status.success(), "{}", combined(&help));
    assert!(
        combined(&help).contains("interop github preview|apply"),
        "{}",
        combined(&help)
    );
    let bare = run_bin(&project, Some(&server), Some(TOKEN), &["interop"]);
    assert_eq!(bare.status.code(), Some(2), "{}", combined(&bare));
    let github_only = run_bin(&project, Some(&server), Some(TOKEN), &["interop", "github"]);
    assert!(github_only.status.success(), "{}", combined(&github_only));
    assert_eq!(
        server.request_count(),
        0,
        "help or usage contacted the remote"
    );
}

#[test]
fn cursor_limits_refetch_and_new_issue_imports_once() {
    let server = TestServer::start();
    server.add_issue(
        "First wave",
        "one",
        "open",
        &[],
        "2027-01-01T00:00:10Z",
        false,
        extra_map(&[]),
    );
    let project = temp_project("cursor");
    let first = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "import", &[]),
    );
    assert!(first.status.success(), "{}", combined(&first));
    assert_eq!(task_files(&project).len(), 1);

    server.clear_last_since();
    server.add_issue(
        "Second wave",
        "two",
        "open",
        &[],
        "2027-01-01T00:00:40Z",
        false,
        extra_map(&[]),
    );
    let second = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "import", &[]),
    );
    assert!(second.status.success(), "{}", combined(&second));
    assert_eq!(
        server.last_since(),
        Some("2027-01-01T00:00:10Z".to_string()),
        "second import did not resume from the saved cursor"
    );
    assert_eq!(task_files(&project).len(), 2);
    let third = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "import", &[]),
    );
    assert!(third.status.success(), "{}", combined(&third));
    assert_eq!(task_files(&project).len(), 2, "cursor re-import duplicated");
}

#[test]
fn preview_export_and_dry_run_write_nothing() {
    let server = TestServer::start();
    let project = temp_project("preview-export");
    let task_id = create_task_direct(&project, "Dry export", "body v1", &[]);
    let created = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "export", &["--task", task_id.as_str()]),
    );
    assert!(created.status.success(), "{}", combined(&created));
    edit_task_direct(
        &project,
        &task_id,
        EditTaskInput {
            title: Some("Dry export v2".to_string()),
            ..EditTaskInput::default()
        },
    );
    let task_path = task_files(&project)[0].clone();
    let before = std::fs::read_to_string(&task_path).expect("task file");
    let mutations_before = server.mutating_requests();
    for args in [
        interop_args("preview", "export", &["--task", task_id.as_str()]),
        interop_args(
            "apply",
            "export",
            &["--dry-run", "--task", task_id.as_str()],
        ),
    ] {
        let output = run_bin(&project, Some(&server), Some(TOKEN), &args);
        assert!(output.status.success(), "{args:?} {}", combined(&output));
        assert!(
            combined(&output).contains("update_remote"),
            "{}",
            combined(&output)
        );
    }
    assert_eq!(
        server.mutating_requests(),
        mutations_before,
        "preview/dry-run wrote remotely"
    );
    assert_eq!(server.issue(1).title, "Dry export");
    assert_eq!(
        std::fs::read_to_string(&task_path).expect("task file"),
        before,
        "dry run rewrote the task"
    );
}

#[test]
fn unauthenticated_preview_fails_closed_and_token_never_leaks() {
    let server = TestServer::start();
    server.set_require_auth(true);
    server.add_issue(
        "Secretless read",
        "body",
        "open",
        &[],
        "2027-01-01T00:00:10Z",
        false,
        extra_map(&[]),
    );
    let project = temp_project("auth");
    let anonymous = run_bin(
        &project,
        Some(&server),
        None,
        &interop_args("preview", "import", &[]),
    );
    assert_eq!(anonymous.status.code(), Some(1), "{}", combined(&anonymous));
    assert!(
        combined(&anonymous).contains("401"),
        "{}",
        combined(&anonymous)
    );
    assert!(task_files(&project).is_empty());

    let authenticated = run_bin(
        &project,
        Some(&server),
        Some(TOKEN),
        &interop_args("apply", "import", &[]),
    );
    assert!(
        authenticated.status.success(),
        "{}",
        combined(&authenticated)
    );
    assert!(server.saw_auth(), "credential was never presented");
    assert_eq!(task_files(&project).len(), 1);
    assert_no_secret(&project, &[combined(&anonymous), combined(&authenticated)]);
}

#[test]
fn credential_from_token_file_and_json_report() {
    let server = TestServer::start();
    server.set_require_auth(true);
    server.add_issue(
        "File credential",
        "body",
        "open",
        &[],
        "2027-01-01T00:00:10Z",
        false,
        extra_map(&[]),
    );
    let project = temp_project("token-file");
    let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
    let token_path = std::env::temp_dir().join(format!(
        "hodei-boards-interop-token-{}-{unique}.txt",
        std::process::id()
    ));
    std::fs::write(&token_path, format!("{TOKEN}\n")).expect("write token file");
    let token_path_text = token_path.to_str().expect("token path utf8");
    let output = run_bin_with_env(
        &project,
        Some(&server),
        None,
        &[("HODEI_BOARDS_GITHUB_TOKEN_FILE", token_path_text)],
        &interop_args("preview", "import", &["--json"]),
    );
    let _ = std::fs::remove_file(&token_path);
    assert!(output.status.success(), "{}", combined(&output));
    assert!(server.saw_auth(), "file credential was never presented");
    assert_eq!(server.mutating_requests(), 0);
    let report: Value =
        serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).expect("json report");
    assert_eq!(report["direction"], json!("import"));
    assert_eq!(report["repo"], json!(REPO));
    assert_eq!(
        report["items"][0]["action"],
        json!("create_local"),
        "unexpected json report: {report}"
    );
    assert_no_secret(&project, &[combined(&output)]);
}

#[test]
fn export_secondary_adoption_same_state_links_existing_issue() {
    let server = TestServer::start();
    server.add_issue(
        "Mirror title",
        "mirror body",
        "open",
        &["bug"],
        "2027-01-01T00:00:10Z",
        false,
        extra_map(&[]),
    );
    let project = temp_project("export-adopt-same-state");
    let task_id = create_task_direct(&project, "Mirror title", "mirror body", &["bug"]);
    let extra = ["--task", task_id.as_str()];
    let args = interop_args("apply", "export", &extra);
    let adopted = run_bin(&project, Some(&server), Some(TOKEN), &args);
    assert!(adopted.status.success(), "{}", combined(&adopted));
    assert!(
        combined(&adopted).contains("converged"),
        "exact mapped match was not adopted by convergence: {}",
        combined(&adopted)
    );
    assert_eq!(server.issue_count(), 1, "adoption created a duplicate");
    assert_eq!(
        server.mutating_requests(),
        0,
        "adoption wrote to the remote"
    );
    let state = read_state(&project);
    let links = state["links"].as_object().expect("links");
    assert_eq!(links.len(), 1, "adopted link not recorded: {state}");
    assert_eq!(
        links["o/r#1"]["task_id"],
        json!(task_id),
        "link points at another task: {state}"
    );
    let tasks = load_tasks(&project);
    let task = tasks.iter().find(|task| task.id == task_id).expect("task");
    assert!(
        task.references
            .iter()
            .any(|reference| reference.contains("/o/r/issues/1")),
        "adoption did not stamp the stable reference: {:?}",
        task.references
    );

    let repeated = run_bin(&project, Some(&server), Some(TOKEN), &args);
    assert!(repeated.status.success(), "{}", combined(&repeated));
    assert!(
        combined(&repeated).contains("skip"),
        "adopted link did not repeat as skip: {}",
        combined(&repeated)
    );
    assert_eq!(server.issue_count(), 1);
    assert_eq!(server.mutating_requests(), 0);
    assert_no_secret(&project, &[combined(&adopted), combined(&repeated)]);
}

#[test]
fn export_secondary_adoption_different_state_conflicts_unapplied() {
    let server = TestServer::start();
    server.add_issue(
        "Mirror title",
        "mirror body",
        "closed",
        &["bug"],
        "2027-01-01T00:00:10Z",
        false,
        extra_map(&[]),
    );
    let project = temp_project("export-adopt-different-state");
    // The local task is open (default status); the unlinked remote
    // issue carries identical title, body and labels but is closed.
    let task_id = create_task_direct(&project, "Mirror title", "mirror body", &["bug"]);
    let extra = ["--task", task_id.as_str()];
    let args = interop_args("apply", "export", &extra);
    let conflicted = run_bin(&project, Some(&server), Some(TOKEN), &args);
    assert_eq!(
        conflicted.status.code(),
        Some(1),
        "state-mismatched candidate must not adopt: {}",
        combined(&conflicted)
    );
    assert!(
        combined(&conflicted).contains("INTEROP_CONFLICT"),
        "{}",
        combined(&conflicted)
    );
    assert_eq!(server.issue_count(), 1, "a new remote issue was created");
    let remote = server.issue(1);
    assert_eq!(remote.state, "closed", "remote issue was mutated");
    assert_eq!(remote.title, "Mirror title");
    assert_eq!(
        server.mutating_requests(),
        0,
        "state-mismatched adoption wrote remotely"
    );
    let state = read_state(&project);
    assert_eq!(
        state["links"].as_object().expect("links").len(),
        0,
        "divergent link was created: {state}"
    );
    let pending = state["pending"].as_array().expect("pending");
    assert_eq!(pending.len(), 1, "candidate not retained: {state}");
    assert_eq!(pending[0]["code"], json!("INTEROP_CONFLICT"));
    assert_eq!(pending[0]["issue_number"], json!(1));
    assert_eq!(pending[0]["task_id"], json!(task_id));
    assert_eq!(
        pending[0]["payload"]["state"],
        json!("open"),
        "retained candidate is not the local one: {state}"
    );
    let tasks = load_tasks(&project);
    let task = tasks.iter().find(|task| task.id == task_id).expect("task");
    assert!(
        !task
            .references
            .iter()
            .any(|reference| reference.contains("/issues/")),
        "rejected adoption stamped a reference: {:?}",
        task.references
    );
    assert_no_secret(&project, &[combined(&conflicted)]);
}

#[test]
fn export_validation_422_is_typed_unapplied_and_retryable() {
    let server = TestServer::start();
    let existing = server.add_issue(
        "Existing title",
        "existing body",
        "open",
        &[],
        "2027-01-01T00:00:10Z",
        false,
        extra_map(&[]),
    );
    // The mock rejects with 422 what GitHub rejects: a missing or
    // blank title on create, a blank title on update, and a state
    // outside open/closed on either write.
    assert_eq!(
        raw_status(&server, "POST", "/repos/o/r/issues", &json!({"body": "x"})),
        422,
        "create without title must be 422"
    );
    assert_eq!(
        raw_status(
            &server,
            "POST",
            "/repos/o/r/issues",
            &json!({"title": "   ", "body": "x"})
        ),
        422,
        "create with blank title must be 422"
    );
    assert_eq!(
        raw_status(
            &server,
            "POST",
            "/repos/o/r/issues",
            &json!({"title": "Ok", "state": "banana"})
        ),
        422,
        "create with invalid state must be 422"
    );
    assert_eq!(
        raw_status(
            &server,
            "PATCH",
            &format!("/repos/o/r/issues/{existing}"),
            &json!({"state": "banana"})
        ),
        422,
        "update with invalid state must be 422"
    );
    assert_eq!(
        raw_status(
            &server,
            "PATCH",
            &format!("/repos/o/r/issues/{existing}"),
            &json!({"title": ""})
        ),
        422,
        "update with blank title must be 422"
    );
    assert_eq!(server.issue_count(), 1, "422 writes created an issue");
    assert_eq!(
        server.issue(existing).state,
        "open",
        "422 update mutated the issue"
    );
    assert_eq!(server.issue(existing).title, "Existing title");

    // The adapter never builds an invalid payload from a task the
    // mutate layer accepted, so force the 422 through an empty local
    // title written straight into the task file, which the loader
    // reads back as an empty title.
    let project = temp_project("export-validation-422");
    let task_id = create_task_direct(&project, "Soon to be blank", "validation body", &[]);
    let task_path = task_files(&project)[0].clone();
    let write_task_file = |title_line: &str| {
        std::fs::write(
            &task_path,
            format!(
                "---\nid: {task_id}\n{title_line}\nstatus: To Do\ncreated_date: '2027-01-01'\nupdated_date: '2027-01-01'\nlabels: []\ndependencies: []\nreferences: []\n---\n\n## Description\n\nvalidation body\n"
            ),
        )
        .expect("rewrite task file")
    };
    write_task_file("title: ''");
    let extra = ["--task", task_id.as_str()];
    let args = interop_args("apply", "export", &extra);
    let failed = run_bin(&project, Some(&server), Some(TOKEN), &args);
    assert_eq!(failed.status.code(), Some(1), "{}", combined(&failed));
    assert!(
        combined(&failed).contains("INTEROP_API_ERROR"),
        "422 did not surface as a typed API error: {}",
        combined(&failed)
    );
    assert!(
        combined(&failed).contains("422"),
        "typed error does not carry the 422 status: {}",
        combined(&failed)
    );
    assert_eq!(
        server.issue_count(),
        1,
        "rejected validation created an issue"
    );
    let state = read_state(&project);
    assert_eq!(
        state["links"].as_object().expect("links").len(),
        0,
        "rejected validation recorded a link: {state}"
    );
    let pending = state["pending"].as_array().expect("pending");
    assert_eq!(pending.len(), 1, "candidate not retained: {state}");
    assert_eq!(pending[0]["code"], json!("INTEROP_API_ERROR"));
    assert_eq!(pending[0]["payload"]["title"], json!(""));

    // Fixing the local title makes the same operation retryable.
    write_task_file("title: Recovered export");
    let retried = run_bin(&project, Some(&server), Some(TOKEN), &args);
    assert!(retried.status.success(), "{}", combined(&retried));
    assert_eq!(
        server.issue_count(),
        2,
        "retry duplicated or lost the issue"
    );
    assert_eq!(server.issue(2).title, "Recovered export");
    assert_no_secret(&project, &[combined(&failed), combined(&retried)]);
}
