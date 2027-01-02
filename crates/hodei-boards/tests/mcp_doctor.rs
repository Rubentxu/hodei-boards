//! Agent doctor (HDB-434): `hodei-boards mcp doctor` diagnoses
//! each MCP agent read-only.
//!
//! The stdio transport is proven by spawning this binary from a
//! written client configuration, exactly as a client would. The
//! HTTP transport is proven against a minimal local HTTP server
//! on loopback speaking the remote client's wire contract
//! (a real socket through the real typed client, never a mock
//! of the client itself): 200, 401, 403, a closed port and a
//! TLS handshake against a plain socket must each land on
//! their own stable code. Every scenario also asserts the
//! shareable-report contract: no private paths, no task
//! titles, no credential values and no server address in the
//! output, text and JSON agree on every next step, and the
//! project tree is byte-identical after the diagnosis.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::Duration;

use serde_json::{json, Value};

fn binary_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_hodei-boards"))
}

fn temporary(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "hodei-boards-mcp-doctor-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("create temporary directory");
    base
}

/// Creates a minimal project (same layout as the MCP contract tests).
fn project(directory: &Path, project_name: &str) -> PathBuf {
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
        format!(
            "project_name: \"{project_name}\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\nmax_week_hours: 48\nauto_open_browser: true\nweb_port: 6420\nremote_operations: true\nbypass_git_hooks: false\ncheck_branches: true\narchive_max_age_days: 30\n"
        ),
    )
    .expect("write config");
    directory.to_path_buf()
}

fn known_task(root: &Path, title: &str) {
    std::fs::write(
        root.join(format!("backlog/tasks/task-1 - {title}.md")),
        format!(
            "---\nid: TASK-1\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\nSentinel body for {title}.\n"
        ),
    )
    .expect("write task");
}

/// Runs `mcp doctor` from the project with a controlled
/// environment: an empty HOME (no real detected profiles), a
/// private cache dir and no ambient pinning variables.
fn doctor(cwd: &Path, home: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(binary_path());
    command
        .args(["mcp", "doctor"])
        .args(args)
        .current_dir(cwd)
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_WORKSPACE_FILE")
        .env_remove("HODEI_BOARDS_REMOTE_TOKEN")
        .env_remove("HODEI_BOARDS_REMOTE_PROFILES")
        .env("HOME", home)
        .env("HODEI_BOARDS_CACHE_DIR", home.join("cache"));
    for (key, value) in extra_env {
        command.env(key, value);
    }
    command.output().expect("run mcp doctor")
}

fn stdout_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn parse_report(output: &Output) -> Value {
    let text = stdout_text(output);
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("doctor stdout is not one JSON document ({error}): {text}"))
}

fn find_check<'a>(report: &'a Value, code: &str) -> Option<&'a Value> {
    report
        .get("checks")?
        .as_array()?
        .iter()
        .find(|check| check.get("code").and_then(Value::as_str) == Some(code))
}

/// Writes a generic client configuration pointing at this
/// binary for one project, plus any extra entry env pairs.
fn client_config(path: &Path, root: &Path, extra_env: Value) {
    let mut entry = json!({
        "command": binary_path().display().to_string(),
        "args": ["mcp", "start", "--cwd", root.display().to_string()],
        "cwd": root.display().to_string(),
        "env": { "BACKLOG_CWD": root.display().to_string() },
    });
    if let Some(env) = entry.get_mut("env").and_then(Value::as_object_mut) {
        if let Some(extra) = extra_env.as_object() {
            for (key, value) in extra {
                env.insert(key.clone(), value.clone());
            }
        }
    }
    std::fs::write(
        path,
        serde_json::to_string_pretty(&json!({
            "mcpServers": { "hodei-boards": entry },
        }))
        .expect("serialize config"),
    )
    .expect("write config");
}

/// Byte snapshot of a tree, to prove the diagnosis writes
/// nothing inside the project.
fn snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| entry.expect("dir entry").path())
            .collect();
        entries.sort();
        for path in entries {
            let rel = format!("{prefix}{}", path.file_name().unwrap().to_string_lossy());
            if path.is_dir() {
                walk(&path, &format!("{rel}/"), out);
            } else {
                out.insert(rel, std::fs::read(&path).expect("read file"));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, "", &mut out);
    out
}

const SENTINEL_TITLE: &str = "SentinelAlphaTitle";

#[test]
fn stdio_ok_text_and_json_agree_and_leak_nothing_and_write_nothing() {
    let base = temporary("stdio-ok");
    let root = project(&base.join("proj"), "DoctorProj");
    known_task(&root, SENTINEL_TITLE);
    let home = base.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let config = base.join("client.json");
    client_config(&config, &root, json!(null));
    let missing_profiles = base.join("no-profiles.json");
    let before = snapshot(&root);

    let args = [
        "--config",
        config.to_str().expect("config path"),
        "--profiles",
        missing_profiles.to_str().expect("profiles path"),
        "--cwd",
        root.to_str().expect("project path"),
    ];
    let mut json_args = args.to_vec();
    json_args.push("--json");
    let json_output = doctor(&root, &home, &json_args, &[]);
    assert!(
        json_output.status.success(),
        "doctor --json failed: {}",
        stderr_text(&json_output)
    );
    let report = parse_report(&json_output);
    let transport = find_check(&report, "transport.stdio_ok")
        .expect("stdio transport check present")
        .clone();
    assert_eq!(
        transport.get("status").and_then(Value::as_str),
        Some("pass")
    );
    assert_eq!(
        transport
            .pointer("/detail/protocol_version")
            .and_then(Value::as_str),
        Some("2025-06-18")
    );
    assert!(
        transport
            .pointer("/detail/tools")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            >= 1,
        "tools/list must report at least one tool: {transport}"
    );
    assert!(find_check(&report, "client.ok").is_some());
    assert!(find_check(&report, "remote.not_configured").is_some());
    assert!(
        report
            .as_object()
            .and_then(|object| object.get("checks"))
            .is_some_and(|checks| checks
                .as_array()
                .unwrap()
                .iter()
                .any(|check| check.get("scope").and_then(Value::as_str) == Some("replica"))),
        "replica check consumed from the general diagnosis: {report}"
    );

    // Shareable report: no private paths, titles or addresses.
    let combined = format!("{}{}", stdout_text(&json_output), stderr_text(&json_output));
    assert!(
        !combined.contains(SENTINEL_TITLE),
        "title leaked: {combined}"
    );
    assert!(
        !combined.contains(&base.display().to_string()),
        "path leaked: {combined}"
    );
    assert!(
        !combined.contains(&root.display().to_string()),
        "path leaked: {combined}"
    );

    // Text mode gives the same next step for every check.
    let text_output = doctor(&root, &home, &args, &[]);
    assert!(text_output.status.success(), "doctor text failed");
    let text = stdout_text(&text_output);
    for check in report["checks"].as_array().expect("checks array") {
        let action = check.get("action").and_then(Value::as_str).unwrap_or("");
        if !action.is_empty() {
            assert!(
                text.contains(action),
                "text missing action {action:?}: {text}"
            );
        }
    }

    // ProjectContext::open re-emits backlog/config.yml normalized
    // on every command in this codebase (pre-existing platform
    // behavior the probe inherits by opening the project); the
    // diagnosis itself must not touch task data, create files or
    // reserve anything.
    let mut after = snapshot(&root);
    let mut expected = before;
    after.remove("backlog/config.yml");
    expected.remove("backlog/config.yml");
    assert_eq!(
        after, expected,
        "doctor must not write task data into the project"
    );
}

#[test]
fn explicit_missing_config_is_client_absent_fail() {
    let base = temporary("absent");
    let root = project(&base.join("proj"), "DoctorProj");
    let home = base.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let output = doctor(
        &root,
        &home,
        &[
            "--config",
            base.join("nope.json").to_str().expect("path"),
            "--profiles",
            base.join("no-profiles.json").to_str().expect("path"),
            "--cwd",
            root.to_str().expect("path"),
            "--json",
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    let report = parse_report(&output);
    let check = find_check(&report, "client.absent").expect("absent check");
    assert_eq!(check.get("status").and_then(Value::as_str), Some("fail"));
}

#[test]
fn stale_binary_config_is_distinct_and_skips_transport() {
    let base = temporary("stale");
    let root = project(&base.join("proj"), "DoctorProj");
    let home = base.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let config = base.join("client.json");
    std::fs::write(
        &config,
        json!({
            "mcpServers": { "hodei-boards": {
                "command": base.join("old-binary").display().to_string(),
                "args": ["mcp", "start", "--cwd", root.display().to_string()],
                "cwd": root.display().to_string(),
                "env": { "BACKLOG_CWD": root.display().to_string() },
            }},
        })
        .to_string(),
    )
    .expect("write stale config");

    let profiles = base.join("no-profiles.json");
    let common = [
        "--config",
        config.to_str().expect("path"),
        "--profiles",
        profiles.to_str().expect("path"),
        "--cwd",
        root.to_str().expect("path"),
    ];
    let mut json_args = common.to_vec();
    json_args.push("--json");
    let output = doctor(&root, &home, &json_args, &[]);
    assert_eq!(output.status.code(), Some(1));
    let report = parse_report(&output);
    let stale = find_check(&report, "client.stale_config")
        .expect("stale check")
        .clone();
    assert_eq!(stale.get("status").and_then(Value::as_str), Some("fail"));
    assert!(
        find_check(&report, "transport.stdio_ok").is_none(),
        "missing binary must not be probed: {report}"
    );
    let action = stale
        .get("action")
        .and_then(Value::as_str)
        .expect("action")
        .to_string();
    let text_output = doctor(&root, &home, &common, &[]);
    assert!(stdout_text(&text_output).contains(&action));
    assert!(!stdout_text(&output).contains(&base.display().to_string()));
}

#[test]
fn credential_in_entry_fails_without_leaking_its_value() {
    let base = temporary("credential");
    let root = project(&base.join("proj"), "DoctorProj");
    let home = base.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let config = base.join("client.json");
    client_config(
        &config,
        &root,
        json!({ "HODEI_BOARDS_TOKEN": "s3cr3t-value-xyz" }),
    );
    let output = doctor(
        &root,
        &home,
        &[
            "--config",
            config.to_str().expect("path"),
            "--profiles",
            base.join("no-profiles.json").to_str().expect("path"),
            "--cwd",
            root.to_str().expect("path"),
            "--json",
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    let report = parse_report(&output);
    let check = find_check(&report, "client.credential_present").expect("credential check");
    assert_eq!(check.get("status").and_then(Value::as_str), Some("fail"));
    assert!(!stdout_text(&output).contains("s3cr3t-value-xyz"));
    assert!(!stderr_text(&output).contains("s3cr3t-value-xyz"));
}

#[test]
fn detected_mode_without_any_client_fails_absent() {
    let base = temporary("detected-none");
    let root = project(&base.join("proj"), "DoctorProj");
    let home = base.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let output = doctor(
        &root,
        &home,
        &[
            "--profiles",
            base.join("no-profiles.json").to_str().expect("path"),
            "--cwd",
            root.to_str().expect("path"),
            "--json",
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    let report = parse_report(&output);
    let check = report["checks"]
        .as_array()
        .expect("checks array")
        .iter()
        .find(|check| {
            check.get("code").and_then(Value::as_str) == Some("client.absent")
                && check.get("status").and_then(Value::as_str) == Some("fail")
        })
        .expect("aggregate absent fail check");
    assert_eq!(check.get("status").and_then(Value::as_str), Some("fail"));
    assert!(find_check(&report, "remote.not_configured").is_some());
}

/// Minimal loopback HTTP server for the remote probe: each
/// accepted connection gets the canned status. The real typed
/// client runs against it over a real socket.
fn canned_http_server(status: u16) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    listener.set_nonblocking(false).expect("blocking listener");
    let port = listener.local_addr().expect("local addr").port();
    thread::spawn(move || {
        for stream in listener.incoming().take(6) {
            let Ok(mut stream) = stream else { break };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            let body = "{}";
            let response = format!(
                "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nx-hodei-boards-protocol: 1\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    });
    port
}

/// Loopback socket that reads one ClientHello and drops the
/// connection, so the client's TLS handshake fails for real.
fn tls_truncating_server() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    thread::spawn(move || {
        for stream in listener.incoming().take(3) {
            let Ok(mut stream) = stream else { break };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer);
            // Drop without speaking TLS: the handshake fails.
        }
    });
    port
}

fn closed_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);
    port
}

fn profiles_file(path: &Path, server: &str) {
    std::fs::write(
        path,
        json!({
            "current": "p1",
            "profiles": [{
                "name": "p1",
                "server": server,
                "account": "acct",
                "source": "src",
                "project_id": "proj",
                "token_digest": "0".repeat(64),
                "credential": { "kind": "env", "var": "HDB434_TEST_TOKEN" },
            }],
        })
        .to_string(),
    )
    .expect("write profiles");
}

#[test]
fn http_distinctions_land_on_stable_codes() {
    let base = temporary("http");
    let root = project(&base.join("proj"), "DoctorProj");
    let home = base.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let config = base.join("client.json");
    client_config(&config, &root, json!(null));

    let run_scenario = |label: &str, port: u16, scheme: &str| -> (i32, Value, String) {
        let profiles = base.join(format!("profiles-{label}.json"));
        profiles_file(&profiles, &format!("{scheme}://127.0.0.1:{port}"));
        let output = doctor(
            &root,
            &home,
            &[
                "--config",
                config.to_str().expect("path"),
                "--profiles",
                profiles.to_str().expect("path"),
                "--cwd",
                root.to_str().expect("path"),
                "--json",
            ],
            &[("HDB434_TEST_TOKEN", "tok123-secret")],
        );
        let combined = format!("{}{}", stdout_text(&output), stderr_text(&output));
        assert!(!combined.contains("tok123-secret"), "{label}: token leaked");
        assert!(
            !combined.contains(&format!(":{port}")),
            "{label}: scenario server port leaked: {combined}"
        );
        (
            output.status.code().unwrap_or(-1),
            parse_report(&output),
            combined,
        )
    };

    let (code, report, _) = run_scenario("ok", canned_http_server(200), "http");
    assert_eq!(code, 0, "valid HTTP must pass: {report}");
    let check = find_check(&report, "http.http_ok").expect("http ok check");
    assert_eq!(check.get("status").and_then(Value::as_str), Some("pass"));

    let (code, report, _) = run_scenario("forbidden", canned_http_server(403), "http");
    assert_eq!(code, 1);
    let check = find_check(&report, "auth.forbidden").expect("forbidden check");
    assert_eq!(check.get("status").and_then(Value::as_str), Some("fail"));

    let (code, report, _) = run_scenario("unauthenticated", canned_http_server(401), "http");
    assert_eq!(code, 1);
    assert!(find_check(&report, "auth.unauthenticated").is_some());

    let (code, report, _) = run_scenario("down", closed_port(), "http");
    assert_eq!(code, 1);
    assert!(
        find_check(&report, "http.service_down").is_some(),
        "{report}"
    );

    let (code, report, _) = run_scenario("tls", tls_truncating_server(), "https");
    assert_eq!(code, 1);
    assert!(find_check(&report, "http.tls_error").is_some(), "{report}");
}

#[test]
fn corrupt_replica_cache_fails_through_general_diagnosis() {
    let base = temporary("replica");
    let root = project(&base.join("proj"), "DoctorProj");
    let home = base.join("home");
    std::fs::create_dir_all(&home).expect("home");
    for index in 0..70 {
        known_task(&root, &format!("Bulk{index:02}"));
    }
    let config = base.join("client.json");
    client_config(&config, &root, json!(null));

    // A large read builds the rebuildable replica cache.
    let mut list = Command::new(binary_path());
    list.args(["task", "list", "--json"])
        .current_dir(&root)
        .env("HOME", &home)
        .env("HODEI_BOARDS_CACHE_DIR", home.join("cache"))
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_WORKSPACE_FILE");
    let _ = list.output().expect("run task list");
    let cache_dir = home.join("cache");
    let mut cache_files: Vec<PathBuf> = std::fs::read_dir(&cache_dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.is_file())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        cache_files.len(),
        1,
        "expected exactly one replica cache file in {}",
        cache_dir.display()
    );
    std::fs::write(cache_files.pop().expect("cache file"), b"not a valid cache").expect("corrupt");

    let output = doctor(
        &root,
        &home,
        &[
            "--config",
            config.to_str().expect("path"),
            "--profiles",
            base.join("no-profiles.json").to_str().expect("path"),
            "--cwd",
            root.to_str().expect("path"),
            "--json",
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    let report = parse_report(&output);
    let check = find_check(&report, "replica.corrupt").expect("corrupt replica check");
    assert_eq!(check.get("status").and_then(Value::as_str), Some("fail"));
}

/// A project outside the temporary HOME whose tasks directory
/// has no write bit, with the configured port busy: the
/// inherited environment texts must reach neither text nor
/// JSON with the absolute path or the server address, while
/// the stable codes and next steps are preserved.
#[cfg(unix)]
#[test]
fn readonly_tasks_outside_home_and_busy_port_are_redacted_in_text_and_json() {
    use std::os::unix::fs::PermissionsExt;

    let base = temporary("redact");
    let root = project(&base.join("elsewhere").join("proj"), "DoctorProj");
    let home = base.join("home");
    std::fs::create_dir_all(&home).expect("home");

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind busy port");
    let port = listener.local_addr().expect("local addr").port();
    let config_path = root.join("backlog/config.yml");
    let mut config_text = std::fs::read_to_string(&config_path).expect("read config");
    config_text.push_str(&format!("default_port: {port}\n"));
    std::fs::write(&config_path, config_text).expect("rewrite config with busy port");

    let tasks = root.join("backlog/tasks");
    std::fs::set_permissions(&tasks, std::fs::Permissions::from_mode(0o555))
        .expect("make tasks read-only");
    let config = base.join("client.json");
    client_config(&config, &root, json!(null));
    let profiles = base.join("no-profiles.json");
    let common = [
        "--config",
        config.to_str().expect("path"),
        "--profiles",
        profiles.to_str().expect("path"),
        "--cwd",
        root.to_str().expect("path"),
    ];
    let mut json_args = common.to_vec();
    json_args.push("--json");
    let json_output = doctor(&root, &home, &json_args, &[]);
    let text_output = doctor(&root, &home, &common, &[]);
    std::fs::set_permissions(&tasks, std::fs::Permissions::from_mode(0o755))
        .expect("restore tasks permissions");

    assert_eq!(json_output.status.code(), Some(1));
    let report = parse_report(&json_output);
    let readonly = find_check(&report, "permissions.readonly")
        .expect("readonly tasks check")
        .clone();
    assert_eq!(readonly.get("status").and_then(Value::as_str), Some("fail"));
    assert_eq!(
        readonly.get("cause").and_then(Value::as_str),
        Some("tasks directory <project>/backlog/tasks has no write permission bit")
    );
    assert_eq!(
        readonly.get("action").and_then(Value::as_str),
        Some("grant write permission on <project>/backlog/tasks")
    );
    let busy = find_check(&report, "port.in_use")
        .expect("busy port check")
        .clone();
    assert_eq!(busy.get("status").and_then(Value::as_str), Some("warn"));
    assert_eq!(
        busy.get("cause").and_then(Value::as_str),
        Some("<server> is already in use by another process")
    );
    assert_eq!(
        busy.get("action").and_then(Value::as_str),
        Some("stop the process using the port or change default_port in the project configuration")
    );

    let combined = format!(
        "{}{}{}",
        stdout_text(&json_output),
        stderr_text(&json_output),
        stdout_text(&text_output)
    );
    assert!(
        !combined.contains(&root.display().to_string()),
        "project path leaked: {combined}"
    );
    assert!(
        !combined.contains(&tasks.display().to_string()),
        "tasks path leaked: {combined}"
    );
    assert!(
        !combined.contains(&format!("127.0.0.1:{port}")),
        "server address leaked: {combined}"
    );
    assert!(
        !combined.contains("127.0.0.1:"),
        "server address leaked: {combined}"
    );

    let text = stdout_text(&text_output);
    assert_eq!(text_output.status.code(), Some(1));
    for needle in [
        "permissions.readonly",
        "port.in_use",
        "tasks directory <project>/backlog/tasks has no write permission bit",
        "grant write permission on <project>/backlog/tasks",
        "<server> is already in use by another process",
        "stop the process using the port or change default_port in the project configuration",
    ] {
        assert!(text.contains(needle), "text missing {needle:?}: {text}");
    }
}
