//! Integration tests for local environment diagnosis (HDB-422).
//!
//! `doctor --support` (text) and `doctor --support --json` report
//! PATH, port, directory write bits and the rebuildable task cache
//! with stable codes, causes and actions. Diagnosis writes
//! nothing; `--fix --yes` moves only a damaged cache file into a
//! reversible `doctor-backup` directory. Simulations are local:
//! a broken PATH value, a listener held by the test itself, a
//! read-only directory mode, and a cache file corrupted by the
//! test after a real load generated it.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("hodei-boards-{label}-{nanos}-{unique}"))
}

fn config_with_port(port: u16) -> String {
    format!(
        "project_name: \"Env Fixture\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/msedit'\nauto_open_browser: true\ndefault_port: {port}\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n"
    )
}

struct TempProject {
    path: PathBuf,
}

impl TempProject {
    fn new(label: &str) -> Self {
        Self::with_port(label, 6420)
    }

    fn with_port(label: &str, port: u16) -> Self {
        let path = unique_temp_dir(label);
        fs::create_dir_all(&path).expect("create temp dir");
        let project = Self { path };
        project.write("backlog/config.yml", &config_with_port(port));
        for directory in [
            "backlog/tasks",
            "backlog/docs",
            "backlog/decisions",
            "backlog/drafts",
            "backlog/archive/tasks",
        ] {
            fs::create_dir_all(project.path.join(directory)).expect("create project directory");
        }
        project
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, relative: &str, content: &str) {
        let target = self.path.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(target, content).expect("write fixture file");
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_env(root: &Path, args: &[&str], extra: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .args(args)
        .current_dir(root)
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE")
        .env_remove("HODEI_BOARDS_WORKSPACE_FILE")
        .env_remove("HODEI_BOARDS_NO_CACHE")
        .env_remove("HODEI_BOARDS_CACHE_DIR");
    for (key, value) in extra {
        command.env(key, value);
    }
    command.output().expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf8 stderr")
}

fn task_markdown(id: &str, title: &str) -> String {
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\ncreated_date: '2026-01-01T00:00:00Z'\ndependencies: []\n---\n\n## Description\n\nBody for {id}.\n"
    )
}

fn check_by_id<'a>(bundle: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    bundle["environment"]["checks"]
        .as_array()
        .expect("checks array")
        .iter()
        .find(|check| check["id"] == id)
        .unwrap_or_else(|| panic!("missing environment check {id} in {bundle}"))
}

fn effective_by_key<'a>(bundle: &'a serde_json::Value, key: &str) -> &'a serde_json::Value {
    bundle["environment"]["effectiveConfig"]
        .as_array()
        .expect("effectiveConfig array")
        .iter()
        .find(|value| value["key"] == key)
        .unwrap_or_else(|| panic!("missing effective config {key} in {bundle}"))
}

fn snapshot_backlog(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(directory: &Path, root: &Path, into: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(_) => return,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, root, into);
            } else {
                let relative = path.strip_prefix(root).expect("under root").to_path_buf();
                into.insert(relative, fs::read(&path).expect("read snapshot file"));
            }
        }
    }
    let mut snapshot = BTreeMap::new();
    walk(&root.join("backlog"), root, &mut snapshot);
    snapshot
}

#[test]
fn support_json_reports_every_check_with_stable_codes() {
    let project = TempProject::new("env-json-healthy");
    project.write(
        "backlog/tasks/task-1 - First.md",
        &task_markdown("task-1", "First"),
    );

    let output = run_env(project.path(), &["doctor", "--support", "--json"], &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "JSON support bundle succeeds: {}",
        stderr(&output)
    );
    let bundle: serde_json::Value =
        serde_json::from_str(&stdout(&output)).expect("stdout is one JSON document");

    for id in [
        "path",
        "port",
        "permissions.backlog",
        "permissions.tasks",
        "cache",
    ] {
        let check = check_by_id(&bundle, id);
        assert!(
            check["code"].is_string(),
            "check {id} carries a code: {check}"
        );
        assert!(
            check["status"].is_string(),
            "check {id} carries a status: {check}"
        );
    }
    let path_code = check_by_id(&bundle, "path")["code"]
        .as_str()
        .expect("path code");
    assert!(
        ["path.ok", "path.binary_not_in_path"].contains(&path_code),
        "unexpected path code {path_code}"
    );
    let port_code = check_by_id(&bundle, "port")["code"]
        .as_str()
        .expect("port code");
    assert!(
        ["port.ok", "port.in_use"].contains(&port_code),
        "unexpected port code {port_code}"
    );
    assert_eq!(
        check_by_id(&bundle, "permissions.tasks")["code"],
        "permissions.ok"
    );
    // One task never reaches the cache writer (64-entry floor), so
    // the located cache file is legitimately absent.
    assert_eq!(check_by_id(&bundle, "cache")["code"], "cache.absent");

    let default_port = effective_by_key(&bundle, "default_port");
    assert_eq!(default_port["value"], "6420");
    assert_eq!(default_port["source"], "config");
    let cache_dir = effective_by_key(&bundle, "cache_dir");
    assert!(cache_dir["value"].is_string() && !cache_dir["value"].as_str().unwrap().is_empty());
    assert!(cache_dir["source"].is_string());
}

#[test]
fn broken_path_is_reported_identically_in_text_and_json() {
    let project = TempProject::new("env-broken-path");
    let broken = [("PATH", "/hdb422-nonexistent-directory")];

    let text_output = run_env(project.path(), &["doctor", "--support"], &broken);
    assert_eq!(text_output.status.code(), Some(0));
    let text = stdout(&text_output);
    assert!(
        text.contains("env.check.path: code=path.binary_not_in_path status=warning"),
        "text names the stable code:\n{text}"
    );
    assert!(text.contains("cause:"), "text carries a cause:\n{text}");
    assert!(text.contains("action:"), "text carries an action:\n{text}");

    let json_output = run_env(project.path(), &["doctor", "--support", "--json"], &broken);
    assert_eq!(json_output.status.code(), Some(0));
    let bundle: serde_json::Value =
        serde_json::from_str(&stdout(&json_output)).expect("JSON bundle parses");
    let check = check_by_id(&bundle, "path");
    assert_eq!(check["code"], "path.binary_not_in_path");
    assert_eq!(check["status"], "warning");
    assert!(
        !check["cause"].as_str().expect("cause").is_empty(),
        "JSON check carries a cause: {check}"
    );
    assert!(
        !check["action"].as_str().expect("action").is_empty(),
        "JSON check carries an action: {check}"
    );
}

#[test]
fn occupied_port_is_reported_without_failing_support() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("listener addr").port();
    let project = TempProject::with_port("env-port-in-use", port);

    let output = run_env(project.path(), &["doctor", "--support", "--json"], &[]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "support stays informational about an occupied port: {}",
        stderr(&output)
    );
    let bundle: serde_json::Value =
        serde_json::from_str(&stdout(&output)).expect("JSON bundle parses");
    let check = check_by_id(&bundle, "port");
    assert_eq!(check["code"], "port.in_use");
    assert_eq!(check["status"], "failure");
    assert!(
        check["action"]
            .as_str()
            .expect("action")
            .contains("default_port"),
        "action names the fix: {check}"
    );
    assert_eq!(
        effective_by_key(&bundle, "default_port")["value"],
        port.to_string()
    );
    drop(listener);
}

#[test]
fn json_flag_requires_support_and_support_rejects_fix() {
    let project = TempProject::new("env-json-combos");

    let lonely = run_env(project.path(), &["doctor", "--json"], &[]);
    assert_eq!(lonely.status.code(), Some(1));
    assert!(
        stderr(&lonely).contains("--json can only be used together with --support"),
        "typed rejection: {}",
        stderr(&lonely)
    );

    let with_fix = run_env(
        project.path(),
        &["doctor", "--support", "--json", "--fix"],
        &[],
    );
    assert_eq!(with_fix.status.code(), Some(1));
    assert!(
        stderr(&with_fix).contains("cannot be combined"),
        "support/fix rejection stays: {}",
        stderr(&with_fix)
    );
}

#[test]
fn disabled_cache_is_reported_with_its_origin() {
    let project = TempProject::new("env-cache-disabled");
    let output = run_env(
        project.path(),
        &["doctor", "--support", "--json"],
        &[("HODEI_BOARDS_NO_CACHE", "1")],
    );
    assert_eq!(output.status.code(), Some(0));
    let bundle: serde_json::Value =
        serde_json::from_str(&stdout(&output)).expect("JSON bundle parses");
    assert_eq!(check_by_id(&bundle, "cache")["code"], "cache.disabled");
    let cache_dir = effective_by_key(&bundle, "cache_dir");
    assert_eq!(cache_dir["value"], "<disabled>");
    assert_eq!(cache_dir["source"], "environment");
}

#[test]
fn support_json_never_leaks_task_content() {
    let project = TempProject::new("env-json-redaction");
    project.write(
        "backlog/tasks/task-1 - JSON-TITLE-MARKER.md",
        &task_markdown("task-1", "JSON-TITLE-MARKER"),
    );
    let body_project_path = project
        .path()
        .join("backlog/tasks/task-1 - JSON-TITLE-MARKER.md");
    let mut body = fs::read_to_string(&body_project_path).expect("read fixture");
    body.push_str("\ntoken=JSON-SECRET-MARKER\n");
    fs::write(&body_project_path, body).expect("extend fixture");

    let output = run_env(project.path(), &["doctor", "--support", "--json"], &[]);
    assert_eq!(output.status.code(), Some(0));
    let text = stdout(&output);
    for marker in ["JSON-TITLE-MARKER", "JSON-SECRET-MARKER"] {
        assert!(
            !text.contains(marker) && !stderr(&output).contains(marker),
            "JSON bundle leaked {marker}:\n{text}"
        );
    }
}

#[cfg(unix)]
#[test]
fn readonly_tasks_directory_is_a_blocking_finding() {
    use std::os::unix::fs::PermissionsExt;

    let project = TempProject::new("env-readonly-tasks");
    project.write(
        "backlog/tasks/task-1 - First.md",
        &task_markdown("task-1", "First"),
    );
    let tasks_dir = project.path().join("backlog/tasks");
    fs::set_permissions(&tasks_dir, fs::Permissions::from_mode(0o555))
        .expect("make tasks directory read-only");

    let json_output = run_env(project.path(), &["doctor", "--support", "--json"], &[]);
    let classic_output = run_env(project.path(), &["doctor"], &[]);
    // Restore writability before any assertion can panic, so the
    // temporary project can always be removed.
    fs::set_permissions(&tasks_dir, fs::Permissions::from_mode(0o755))
        .expect("restore tasks directory permissions");

    assert_eq!(json_output.status.code(), Some(0));
    let bundle: serde_json::Value =
        serde_json::from_str(&stdout(&json_output)).expect("JSON bundle parses");
    let check = check_by_id(&bundle, "permissions.tasks");
    assert_eq!(check["code"], "permissions.readonly");
    assert_eq!(check["status"], "failure");

    assert_eq!(
        classic_output.status.code(),
        Some(1),
        "classic doctor fails on a read-only owned directory: {}",
        stdout(&classic_output)
    );
    assert!(
        stdout(&classic_output).contains("code=permissions.readonly"),
        "classic preview names the code:\n{}",
        stdout(&classic_output)
    );
}

#[test]
fn damaged_cache_preview_writes_nothing_fix_moves_it_aside_once() {
    let project = TempProject::new("env-cache-repair");
    // The on-disk cache is only written at 64+ entries; generate a
    // real cache file with a full load, then drop back below the
    // floor so later reads use the direct path and cannot rebuild
    // (or hide) the damage the test is about to cause.
    for index in 1..=64 {
        let id = format!("task-{index}");
        project.write(
            &format!("backlog/tasks/{id} - Generated {index}.md"),
            &task_markdown(&id, &format!("Generated {index}")),
        );
    }
    let cache_dir = unique_temp_dir("env-cache");
    fs::create_dir_all(&cache_dir).expect("create cache dir");
    let cache_env = [(
        "HODEI_BOARDS_CACHE_DIR",
        cache_dir.to_str().expect("utf8 cache path"),
    )];

    let list = run_env(project.path(), &["task", "list"], &cache_env);
    assert_eq!(
        list.status.code(),
        Some(0),
        "load succeeds: {}",
        stderr(&list)
    );
    let cache_files: Vec<PathBuf> = fs::read_dir(&cache_dir)
        .expect("read cache dir")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension().is_some_and(|ext| ext == "bin")
                && path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with("tasks-"))
        })
        .collect();
    assert_eq!(cache_files.len(), 1, "one real cache file generated");
    let cache_file = cache_files[0].clone();

    for index in 3..=64 {
        fs::remove_file(
            project
                .path()
                .join(format!("backlog/tasks/task-{index} - Generated {index}.md")),
        )
        .expect("trim fixture below cache floor");
    }
    let before = snapshot_backlog(project.path());
    fs::write(&cache_file, b"HDB422-CORRUPT").expect("corrupt the cache file");

    let preview = run_env(project.path(), &["doctor"], &cache_env);
    assert_eq!(
        preview.status.code(),
        Some(1),
        "preview fails on damaged cache:\n{}",
        stdout(&preview)
    );
    let preview_text = stdout(&preview);
    assert!(
        preview_text.contains("code=cache.corrupt"),
        "preview names the stable code:\n{preview_text}"
    );
    assert!(
        preview_text.contains("doctor-backup"),
        "preview names the reversible destination:\n{preview_text}"
    );
    assert!(
        !cache_dir.join("doctor-backup").exists(),
        "diagnosis alone creates no backup"
    );
    assert_eq!(
        snapshot_backlog(project.path()),
        before,
        "diagnosis wrote nothing in the project"
    );

    let fixed = run_env(project.path(), &["doctor", "--fix", "--yes"], &cache_env);
    assert_eq!(
        fixed.status.code(),
        Some(0),
        "fix succeeds: {}\n{}",
        stderr(&fixed),
        stdout(&fixed)
    );
    assert!(
        stdout(&fixed).contains("Moved damaged cache file"),
        "fix reports the move:\n{}",
        stdout(&fixed)
    );
    let backup_dir = cache_dir.join("doctor-backup");
    let backed_up: Vec<PathBuf> = fs::read_dir(&backup_dir)
        .expect("backup dir exists")
        .flatten()
        .map(|entry| entry.path())
        .collect();
    assert_eq!(backed_up.len(), 1, "exactly one file moved aside");
    assert_eq!(
        fs::read(&backed_up[0]).expect("read backup"),
        b"HDB422-CORRUPT",
        "the damaged bytes are preserved for a manual move back"
    );
    assert!(!cache_file.exists(), "damaged file left the cache root");
    assert_eq!(
        snapshot_backlog(project.path()),
        before,
        "cache repair never touches the project"
    );

    let second = run_env(project.path(), &["doctor", "--fix", "--yes"], &cache_env);
    assert_eq!(
        second.status.code(),
        Some(0),
        "second run is a no-op success"
    );
    let backed_up_again: Vec<PathBuf> = fs::read_dir(&backup_dir)
        .expect("backup dir still exists")
        .flatten()
        .map(|entry| entry.path())
        .collect();
    assert_eq!(
        backed_up_again.len(),
        1,
        "second execution moves nothing and modifies no valid data"
    );
    assert_eq!(snapshot_backlog(project.path()), before);

    let _ = fs::remove_dir_all(&cache_dir);
}
