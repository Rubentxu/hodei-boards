//! Contract tests for multiproyecto workspaces: manifest listing,
//! per-operation selection, workspace records and decision promotion.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command.env_remove("BACKLOG_CWD");
    command.env_remove("HODEI_BOARDS_WORKSPACE_FILE");
    command
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hodei-boards-workspace-test-{}-{tag}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn make_project(root: &Path, name: &str, project_name: &str) {
    let project = root.join(name);
    fs::create_dir_all(project.join("backlog/tasks")).expect("project layout");
    fs::create_dir_all(project.join("backlog/drafts")).expect("project layout");
    fs::create_dir_all(project.join("backlog/docs")).expect("project layout");
    fs::create_dir_all(project.join("backlog/decisions")).expect("project layout");
    fs::write(
        project.join("backlog/config.yml"),
        format!("project_name: {project_name}\nstatuses: [Open, Done]\n"),
    )
    .expect("config");
}

fn run(cwd: &Path, args: &[&str]) -> Output {
    binary()
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run binary")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn workspace_list_reports_counts_alias_and_missing_projects() {
    let root = scratch("list");
    make_project(&root, "a", "Alpha");
    make_project(&root, "b", "Beta");
    fs::create_dir_all(root.join("empty")).expect("empty dir");
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("a"), root.join("alink")).expect("symlink");
    fs::write(
        root.join("backlog-workspace.yml"),
        "projects:\n  alpha: {path: a}\n  beta: {name: Bee, path: b}\n  gone: {path: missing}\n  empty: {path: empty}\n  alias: {path: alink}\n",
    )
    .expect("manifest");

    let output = run(&root, &["workspace", "list", "--json"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("\"id\": \"alpha\""), "{text}");
    assert!(text.contains("\"name\": \"Bee\""), "{text}");
    assert!(text.contains("\"projectName\"") == false, "{text}");
    assert!(
        text.contains("ENOENT: no such file or directory, lstat"),
        "{text}"
    );
    assert!(
        text.contains("Same project data directory as"),
        "alias must be reported: {text}"
    );
    assert!(
        text.contains("No readable Backlog project configuration found."),
        "{text}"
    );

    let plain = run(&root, &["workspace", "list", "--plain"]);
    assert!(plain.status.success());
    let text = stdout(&plain);
    assert!(text.contains("alpha (alpha)"), "{text}");
    assert!(text.contains("Bee (beta)"), "{text}");
    assert!(text.contains("Prefix: task"), "{text}");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn selection_is_required_and_writes_land_in_the_selected_project() {
    let root = scratch("selection");
    make_project(&root, "a", "Alpha");
    make_project(&root, "b", "Beta");
    fs::write(
        root.join("backlog-workspace.yml"),
        "projects:\n  alpha: {path: a}\n  beta: {path: b}\n",
    )
    .expect("manifest");

    let unselected = run(&root, &["task", "list", "--plain"]);
    assert!(!unselected.status.success());
    assert!(
        stderr(&unselected).contains("Choose a project with --workspace-project <key>."),
        "{}",
        stderr(&unselected)
    );

    let created = run(
        &root,
        &[
            "--workspace-project",
            "alpha",
            "task",
            "create",
            "Alpha only task",
            "--plain",
        ],
    );
    assert!(created.status.success(), "stderr: {}", stderr(&created));
    let alpha_tasks = root.join("a/backlog/tasks");
    let beta_tasks = root.join("b/backlog/tasks");
    let count_files = |dir: &Path| {
        fs::read_dir(dir)
            .map(|entries| entries.flatten().count())
            .unwrap_or(0)
    };
    assert_eq!(count_files(&alpha_tasks), 1, "task must land in alpha");
    assert_eq!(count_files(&beta_tasks), 0, "beta must stay untouched");

    let unknown = run(&root, &["--workspace-project", "nope", "task", "list"]);
    assert!(!unknown.status.success());
    assert!(
        stderr(&unknown).contains("Unknown workspace project \"nope\"."),
        "{}",
        stderr(&unknown)
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn duplicate_manifest_keys_are_rejected() {
    let root = scratch("duplicate");
    fs::write(
        root.join("backlog-workspace.yml"),
        "projects:\n  api: {path: one}\n  api: {path: two}\n",
    )
    .expect("manifest");
    let output = run(&root, &["workspace", "list", "--json"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("Map keys must be unique"),
        "{}",
        stderr(&output)
    );
    assert!(stdout(&output).is_empty());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn workspace_records_and_decision_promotion_keep_provenance() {
    let root = scratch("records");
    make_project(&root, "a", "Alpha");
    fs::write(
        root.join("backlog-workspace.yml"),
        "projects:\n  alpha: {path: a}\n",
    )
    .expect("manifest");

    let doc = run(&root, &["workspace", "doc", "create", "Team Guide"]);
    assert!(doc.status.success(), "stderr: {}", stderr(&doc));
    assert!(
        stdout(&doc).contains("Created document doc-1"),
        "{}",
        stdout(&doc)
    );
    assert!(root
        .join("backlog/docs")
        .join("doc-1 - Team-Guide.md")
        .exists());

    let decision = run(
        &root,
        &[
            "--workspace-project",
            "alpha",
            "decision",
            "create",
            "Use Postgres",
            "--plain",
        ],
    );
    assert!(decision.status.success(), "stderr: {}", stderr(&decision));
    let source = root.join("a/backlog/decisions/decision-1 - Use-Postgres.md");
    assert!(source.exists());

    let promoted = run(
        &root,
        &["workspace", "decision", "promote", "alpha", "decision-1"],
    );
    assert!(promoted.status.success(), "stderr: {}", stderr(&promoted));
    assert!(
        stdout(&promoted).contains("Moved alpha/decision-1 to the workspace as decision-1."),
        "{}",
        stdout(&promoted)
    );
    assert!(!source.exists(), "project copy must be removed");
    let moved = fs::read_to_string(root.join("backlog/decisions/decision-1 - Use-Postgres.md"))
        .expect("workspace decision");
    assert!(moved.contains("source_project: alpha"), "{moved}");
    assert!(moved.contains("source_decision: decision-1"), "{moved}");
    assert!(!moved.contains("promotion_pending"), "{moved}");

    let again = run(
        &root,
        &["workspace", "decision", "promote", "alpha", "decision-1"],
    );
    assert!(!again.status.success());
    assert!(
        stderr(&again).contains("No active decision decision-1 in alpha."),
        "{}",
        stderr(&again)
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn mcp_workspace_scope_lists_only_workspace_tools() {
    let root = scratch("mcp");
    make_project(&root, "a", "Alpha");
    fs::write(
        root.join("backlog-workspace.yml"),
        "projects:\n  alpha: {path: a}\n",
    )
    .expect("manifest");

    let mut child = binary()
        .args(["mcp", "start"])
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn mcp");
    let mut stdin = child.stdin.take().expect("stdin");
    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{{\"protocolVersion\":\"2024-11-05\",\"capabilities\":{{}},\"clientInfo\":{{\"name\":\"test\",\"version\":\"0\"}}}}}}"
    )
    .expect("write initialize");
    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\",\"params\":{{}}}}"
    )
    .expect("write initialized");
    writeln!(
        stdin,
        "{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{{}}}}"
    )
    .expect("write tools/list");
    drop(stdin);
    let output = child.wait_with_output().expect("mcp output");
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(text.contains("\"workspace_list_projects\""), "{text}");
    assert!(text.contains("\"workspace_project_call\""), "{text}");
    assert!(text.contains("\"workspace_decision_promote\""), "{text}");
    assert!(!text.contains("\"name\":\"task_create\""), "{text}");

    let _ = fs::remove_dir_all(&root);
}
