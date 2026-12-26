//! Integration tests for project resolution explanation (HDB-67):
//! `context explain` origins and scopes for `.board`, local Git and
//! personal associations, ambiguity blocking writes, and the
//! unassociated BACKLOG_CWD / --cwd / .backlog-workspace / autonomous
//! Markdown modes.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "hodei-boards-ctx-resolution-{tag}-{nanos}-{unique}"
    ));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command.env_remove("BACKLOG_CWD");
    command.env_remove("HODEI_BOARDS_ASSOCIATION_FILE");
    command.env_remove("HODEI_BOARDS_WORKSPACE_FILE");
    command
}

fn run(cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = binary();
    command.args(args).current_dir(cwd);
    for (key, value) in env {
        command.env(key, value);
    }
    command.output().expect("run binary")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf8 stderr")
}

fn git(cwd: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn make_project(root: &Path, project_name: &str) {
    fs::create_dir_all(root.join("backlog/tasks")).expect("tasks dir");
    fs::create_dir_all(root.join("backlog/drafts")).expect("drafts dir");
    fs::write(
        root.join("backlog/config.yml"),
        format!(
            "project_name: \"{project_name}\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nfilesystem_only: true\nauto_commit: false\nremote_operations: false\ncheck_active_branches: false\n"
        ),
    )
    .expect("config");
}

fn explain_json(cwd: &Path, env: &[(&str, &str)]) -> Value {
    let output = run(cwd, &["context", "explain", "--json"], env);
    assert!(
        output.status.success(),
        "explain failed: stderr={} stdout={}",
        stderr(&output),
        stdout(&output)
    );
    serde_json::from_str(&stdout(&output)).expect("explain JSON")
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).expect("canonicalize")
}

fn task_files(root: &Path) -> Vec<PathBuf> {
    let dir = root.join("backlog/tasks");
    match fs::read_dir(&dir) {
        Ok(entries) => entries.flatten().map(|entry| entry.path()).collect(),
        Err(_) => Vec::new(),
    }
}

#[test]
fn explain_reports_git_local_scope_from_subdir_with_several_remotes() {
    let root = scratch("git-local");
    make_project(&root, "Mono Project");
    git(&root, &["init", "-q"]);
    git(
        &root,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/org/mono.git",
        ],
    );
    git(
        &root,
        &[
            "remote",
            "add",
            "upstream",
            "https://example.invalid/up/mono.git",
        ],
    );
    let deep = root.join("crates/media/deep");
    fs::create_dir_all(&deep).expect("deep dir");

    let explained = explain_json(&deep, &[]);
    assert_eq!(explained["schemaVersion"], 1, "{explained}");
    assert_eq!(explained["origin"], "git-local", "{explained}");
    assert_eq!(explained["ambiguous"], false, "{explained}");
    assert_eq!(explained["instance"], "local", "{explained}");
    assert_eq!(explained["tenant"], "local", "{explained}");
    assert_eq!(explained["project"], "Mono-Project", "{explained}");
    assert_eq!(explained["source"], "Mono-Project", "{explained}");
    assert_eq!(
        explained["selectedRoot"],
        canonical(&root).display().to_string(),
        "{explained}"
    );
    let repository = &explained["candidates"][0]["repository"];
    assert_eq!(
        repository["root"],
        canonical(&root).display().to_string(),
        "{explained}"
    );
    let remotes: Vec<(&str, &str)> = repository["remotes"]
        .as_array()
        .expect("remotes array")
        .iter()
        .map(|remote| {
            (
                remote["name"].as_str().expect("remote name"),
                remote["url"].as_str().expect("remote url"),
            )
        })
        .collect();
    assert_eq!(
        remotes,
        vec![
            ("origin", "https://example.invalid/org/mono.git"),
            ("upstream", "https://example.invalid/up/mono.git"),
        ],
        "{explained}"
    );
    assert_eq!(repository["declaredRepository"], Value::Null, "{explained}");
    assert_eq!(repository["repositoryMatches"], Value::Null, "{explained}");

    let plain = run(&deep, &["context", "explain", "--plain"], &[]);
    assert!(plain.status.success(), "stderr: {}", stderr(&plain));
    let text = stdout(&plain);
    for needle in [
        "origin: git-local",
        "instance: local",
        "tenant: local",
        "project: Mono-Project",
        "source: Mono-Project",
        "origin=https://example.invalid/org/mono.git",
        "upstream=https://example.invalid/up/mono.git",
    ] {
        assert!(
            text.contains(needle),
            "plain explain missing {needle}: {text}"
        );
    }

    // Reads still resolve from the subdirectory (single candidate).
    let listed = run(&deep, &["task", "list", "--plain"], &[]);
    assert!(listed.status.success(), "stderr: {}", stderr(&listed));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn explain_uses_board_file_when_repository_matches() {
    let root = scratch("board-file");
    make_project(&root, "Mono Project");
    git(&root, &["init", "-q"]);
    git(
        &root,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/org/mono.git",
        ],
    );
    fs::write(
        root.join(".board"),
        "instance: hodei.example\ntenant: acme\nproject: boards\nsource: mono-main\nrepository: https://example.invalid/org/mono\n",
    )
    .expect(".board");
    let deep = root.join("docs/guide");
    fs::create_dir_all(&deep).expect("deep dir");

    let explained = explain_json(&deep, &[]);
    assert_eq!(explained["origin"], "board-file", "{explained}");
    assert_eq!(explained["instance"], "hodei.example", "{explained}");
    assert_eq!(explained["tenant"], "acme", "{explained}");
    assert_eq!(explained["project"], "boards", "{explained}");
    assert_eq!(explained["source"], "mono-main", "{explained}");
    let candidate = &explained["candidates"][0];
    assert_eq!(candidate["associationRejected"], false, "{explained}");
    assert_eq!(
        candidate["repository"]["repositoryMatches"], true,
        "{explained}"
    );
    assert!(
        candidate["associationPath"]
            .as_str()
            .expect("association path")
            .ends_with(".board"),
        "{explained}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn fork_does_not_inherit_board_association() {
    let root = scratch("fork");
    make_project(&root, "Mono Project");
    git(&root, &["init", "-q"]);
    // A fork: its origin is not the repository the .board declares.
    git(
        &root,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/fork/mono.git",
        ],
    );
    fs::write(
        root.join(".board"),
        "instance: hodei.example\ntenant: acme\nproject: boards\nsource: mono-main\nrepository: https://example.invalid/org/mono.git\n",
    )
    .expect(".board");

    let explained = explain_json(&root, &[]);
    assert_eq!(explained["origin"], "git-local", "{explained}");
    assert_eq!(explained["tenant"], "local", "{explained}");
    assert_eq!(explained["instance"], "local", "{explained}");
    let candidate = &explained["candidates"][0];
    assert_eq!(candidate["associationRejected"], true, "{explained}");
    assert_eq!(
        candidate["repository"]["repositoryMatches"], false,
        "{explained}"
    );
    assert!(
        candidate["rejectionReason"]
            .as_str()
            .expect("rejection reason")
            .contains("does not inherit"),
        "{explained}"
    );

    // The fork remains a working autonomous local project: writes land
    // locally without inheriting the declared authorization scope.
    let created = run(
        &root,
        &["task", "create", "Fork local task", "--plain"],
        &[],
    );
    assert!(created.status.success(), "stderr: {}", stderr(&created));
    assert_eq!(task_files(&root).len(), 1, "fork write must stay local");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn personal_association_applies_and_wins_over_board_file() {
    let root = scratch("personal");
    make_project(&root, "Mono Project");
    git(&root, &["init", "-q"]);
    git(
        &root,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/org/mono.git",
        ],
    );
    fs::write(
        root.join(".board"),
        "tenant: acme\ninstance: shared.example\n",
    )
    .expect(".board");
    let personal = root.join("personal.board");
    fs::write(
        &personal,
        "instance: personal.example\ntenant: personal-tenant\nproject: mine\nsource: mono-mine\nrepository: git@example.invalid:org/mono.git\n",
    )
    .expect("personal association");

    let explained = explain_json(
        &root,
        &[(
            "HODEI_BOARDS_ASSOCIATION_FILE",
            personal.to_str().expect("utf8 path"),
        )],
    );
    assert_eq!(explained["origin"], "personal-association", "{explained}");
    assert_eq!(explained["instance"], "personal.example", "{explained}");
    assert_eq!(explained["tenant"], "personal-tenant", "{explained}");
    assert_eq!(explained["project"], "mine", "{explained}");
    assert_eq!(explained["source"], "mono-mine", "{explained}");

    let missing = run(
        &root,
        &["context", "explain", "--json"],
        &[(
            "HODEI_BOARDS_ASSOCIATION_FILE",
            root.join("absent.board").to_str().expect("utf8 path"),
        )],
    );
    assert!(!missing.status.success());
    assert!(
        stderr(&missing).contains("HODEI_BOARDS_ASSOCIATION_FILE"),
        "stderr: {}",
        stderr(&missing)
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ambiguous_candidates_block_writes_until_explicit_selection() {
    let root = scratch("ambiguous");
    make_project(&root, "Outer Project");
    git(&root, &["init", "-q"]);
    let inner = root.join("pkg/inner");
    make_project(&inner, "Inner Project");
    let deep = inner.join("deep");
    fs::create_dir_all(&deep).expect("deep dir");

    let explained = explain_json(&deep, &[]);
    assert_eq!(explained["ambiguous"], true, "{explained}");
    assert_eq!(explained["origin"], Value::Null, "{explained}");
    assert_eq!(
        explained["candidates"]
            .as_array()
            .expect("candidates")
            .len(),
        2,
        "{explained}"
    );
    assert_eq!(
        explained["candidates"][0]["root"],
        canonical(&inner).display().to_string(),
        "{explained}"
    );
    assert_eq!(
        explained["candidates"][1]["root"],
        canonical(&root).display().to_string(),
        "{explained}"
    );
    assert_eq!(explained["candidates"][0]["selected"], false, "{explained}");

    let blocked = run(&deep, &["task", "create", "Blocked task", "--plain"], &[]);
    assert!(!blocked.status.success(), "ambiguous write must fail");
    let message = stderr(&blocked);
    assert!(message.contains("Ambiguous project"), "stderr: {message}");
    assert!(message.contains("context explain"), "stderr: {message}");
    assert!(
        task_files(&inner).is_empty() && task_files(&root).is_empty(),
        "no write may land while ambiguous"
    );

    // Explicit selection: BACKLOG_CWD naming exactly one root.
    let inner_root = inner.to_str().expect("utf8 path").to_string();
    let created_inner = run(
        &deep,
        &["task", "create", "Inner selected task", "--plain"],
        &[("BACKLOG_CWD", &inner_root)],
    );
    assert!(
        created_inner.status.success(),
        "stderr: {}",
        stderr(&created_inner)
    );
    assert_eq!(task_files(&inner).len(), 1);
    assert!(task_files(&root).is_empty());

    let outer_root = root.to_str().expect("utf8 path").to_string();
    let created_outer = run(
        &deep,
        &["task", "create", "Outer selected task", "--plain"],
        &[("BACKLOG_CWD", &outer_root)],
    );
    assert!(
        created_outer.status.success(),
        "stderr: {}",
        stderr(&created_outer)
    );
    assert_eq!(task_files(&root).len(), 1);

    // Running from exactly a candidate root is also explicit selection.
    let from_root = run(
        &inner,
        &["task", "create", "Root selected task", "--plain"],
        &[],
    );
    assert!(from_root.status.success(), "stderr: {}", stderr(&from_root));
    assert_eq!(task_files(&inner).len(), 2);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn unassociated_modes_keep_working() {
    // Autonomous Markdown project: no Git, no association.
    let root = scratch("autonomous");
    make_project(&root, "Solo Project");
    let explained = explain_json(&root, &[]);
    assert_eq!(explained["origin"], "local-markdown", "{explained}");
    assert_eq!(explained["tenant"], "local", "{explained}");
    assert_eq!(
        explained["candidates"][0]["repository"]["root"],
        Value::Null,
        "{explained}"
    );
    assert_eq!(
        explained["candidates"][0]["repository"]["remotes"]
            .as_array()
            .expect("remotes")
            .len(),
        0,
        "{explained}"
    );
    let listed = run(&root, &["task", "list", "--plain"], &[]);
    assert!(listed.status.success(), "stderr: {}", stderr(&listed));

    // BACKLOG_CWD from an unrelated directory still resolves.
    let elsewhere = scratch("elsewhere");
    let via_env = run(
        &elsewhere,
        &["task", "list", "--plain"],
        &[("BACKLOG_CWD", root.to_str().expect("utf8 path"))],
    );
    assert!(via_env.status.success(), "stderr: {}", stderr(&via_env));

    // --cwd on context explain resolves from an unrelated directory.
    let via_cwd = run(
        &elsewhere,
        &[
            "context",
            "explain",
            "--cwd",
            root.to_str().expect("utf8 path"),
            "--json",
        ],
        &[],
    );
    assert!(via_cwd.status.success(), "stderr: {}", stderr(&via_cwd));
    let cwd_explained: Value = serde_json::from_str(&stdout(&via_cwd)).expect("explain JSON");
    assert_eq!(cwd_explained["origin"], "local-markdown", "{cwd_explained}");

    // .backlog-workspace locator naming a non-default manifest, with
    // --workspace-project selection from the workspace root and below.
    let ws = scratch("ws-locator");
    make_project(&ws.join("a"), "Alpha");
    make_project(&ws.join("b"), "Beta");
    fs::write(
        ws.join("ws-alt.yml"),
        "projects:\n  alpha: {path: a}\n  beta: {path: b}\n",
    )
    .expect("manifest");
    fs::write(ws.join(".backlog-workspace"), "ws-alt.yml\n").expect("locator");
    let created = run(
        &ws,
        &[
            "--workspace-project",
            "alpha",
            "task",
            "create",
            "Alpha via locator",
            "--plain",
        ],
        &[],
    );
    assert!(created.status.success(), "stderr: {}", stderr(&created));
    assert_eq!(task_files(&ws.join("a")).len(), 1);
    assert!(task_files(&ws.join("b")).is_empty());
    let nested = ws.join("a/nested");
    fs::create_dir_all(&nested).expect("nested");
    let listed_ws = run(
        &nested,
        &["--workspace-project", "alpha", "task", "list", "--plain"],
        &[],
    );
    assert!(listed_ws.status.success(), "stderr: {}", stderr(&listed_ws));
    assert!(
        stdout(&listed_ws).contains("Alpha via locator"),
        "{}",
        stdout(&listed_ws)
    );

    // No project anywhere: explain reports it and exits 1.
    let empty = scratch("empty");
    let missing = run(&empty, &["context", "explain", "--json"], &[]);
    assert!(!missing.status.success());
    let missing_doc: Value = serde_json::from_str(&stdout(&missing)).expect("explain JSON");
    assert_eq!(
        missing_doc["candidates"]
            .as_array()
            .expect("candidates")
            .len(),
        0
    );

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&elsewhere);
    let _ = fs::remove_dir_all(&ws);
    let _ = fs::remove_dir_all(&empty);
}

/// The sectioned design form (B1): `[board]` scope plus
/// `[repository] name` path identity, in `.board` and in a personal
/// association file.
#[test]
fn explain_uses_board_file_in_design_form() {
    let root = scratch("board-design");
    make_project(&root, "Mono Project");
    git(&root, &["init", "-q"]);
    git(
        &root,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/org/mono.git",
        ],
    );
    fs::write(
        root.join(".board"),
        "version = 1\n[board]\ninstance = \"hodei.example\"\ntenant = \"acme\"\nproject = \"boards\"\n[repository]\nname = \"org/mono\"\n",
    )
    .expect(".board");

    let explained = explain_json(&root, &[]);
    assert_eq!(explained["origin"], "board-file", "{explained}");
    assert_eq!(explained["instance"], "hodei.example", "{explained}");
    assert_eq!(explained["tenant"], "acme", "{explained}");
    assert_eq!(explained["project"], "boards", "{explained}");
    let candidate = &explained["candidates"][0];
    assert_eq!(
        candidate["repository"]["declaredRepository"], "org/mono",
        "{explained}"
    );
    assert_eq!(
        candidate["repository"]["repositoryMatches"], true,
        "{explained}"
    );
    assert_eq!(candidate["associationRejected"], false, "{explained}");

    // The personal association accepts the same design form and wins.
    let personal = root.join("personal.board");
    fs::write(
        &personal,
        "version = 1\n[board]\ninstance = \"personal.example\"\ntenant = \"personal-tenant\"\n[repository]\nname = \"org/mono\"\n",
    )
    .expect("personal association");
    let explained = explain_json(
        &root,
        &[(
            "HODEI_BOARDS_ASSOCIATION_FILE",
            personal.to_str().expect("utf8 path"),
        )],
    );
    assert_eq!(explained["origin"], "personal-association", "{explained}");
    assert_eq!(explained["tenant"], "personal-tenant", "{explained}");

    let _ = fs::remove_dir_all(&root);
}

/// B1 fork probe in the design form (and its colon-separator variant):
/// a declared `[repository] name` that matches no real remote rejects
/// the association — scope is never applied with a null match.
#[test]
fn fork_probe_in_design_form_is_rejected() {
    let scenarios: [(&str, &str, Option<&str>); 3] = [
        (
            "toml-fork",
            "version = 1\n[board]\ninstance = \"hodei.example\"\ntenant = \"acme\"\nproject = \"boards\"\n[repository]\nname = \"org/mono\"\n",
            Some("https://example.invalid/fork/mono.git"),
        ),
        (
            "colon-fork",
            "[board]\ninstance: hodei.example\ntenant: acme\nproject: boards\n[repository]\nname: org/mono\n",
            Some("https://example.invalid/fork/mono.git"),
        ),
        (
            "toml-no-remote",
            "version = 1\n[board]\ninstance = \"hodei.example\"\ntenant = \"acme\"\nproject = \"boards\"\n[repository]\nname = \"org/mono\"\n",
            None,
        ),
    ];
    for (tag, board_content, remote_url) in scenarios {
        let root = scratch(tag);
        make_project(&root, "Mono Project");
        git(&root, &["init", "-q"]);
        if let Some(url) = remote_url {
            git(&root, &["remote", "add", "origin", url]);
        }
        fs::write(root.join(".board"), board_content).expect(".board");

        let explained = explain_json(&root, &[]);
        assert_eq!(explained["origin"], "git-local", "{tag}: {explained}");
        assert_eq!(explained["tenant"], "local", "{tag}: {explained}");
        assert_eq!(explained["instance"], "local", "{tag}: {explained}");
        let candidate = &explained["candidates"][0];
        assert_eq!(candidate["associationRejected"], true, "{tag}: {explained}");
        assert_eq!(
            candidate["repository"]["declaredRepository"], "org/mono",
            "{tag}: {explained}"
        );
        assert_eq!(
            candidate["repository"]["repositoryMatches"], false,
            "{tag}: {explained}"
        );

        let _ = fs::remove_dir_all(&root);
    }
}
