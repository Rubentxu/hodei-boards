//! HDB-41 (UX-03) integration: two projects reusing the same
//! visible task id keep distinct tasks under the complete global
//! key, portable links cross only to their authorized owner
//! (uniform not-found otherwise), a shared descendant reached by
//! several paths/projects is counted once, unknown dependencies
//! are never unblocked, a down or stale source degrades to
//! partial coverage with its served revision while the rest
//! stays useful, rebuilding the derived index writes no task
//! byte, editing through the portfolio goes through the owning
//! source service and returns its receipt/revision, and the API
//! and CLI return the same authorized view for one principal.

use std::collections::BTreeMap;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::interfaces::local_api::{router, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::{WorkFilter, DEFAULT_MAX_SOURCE_AGE_SECS};
use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb41-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    root
}

fn write_project(root: &Path, name: &str) {
    fs::write(
        root.join("backlog/config.yml"),
        format!(
            "project_name: \"{name}\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/bin/true\"\nauto_open_browser: false\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: false\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"TASK\"\n"
        ),
    )
    .expect("write config");
}

fn write_task(
    root: &Path,
    file: &str,
    id: &str,
    title: &str,
    status: &str,
    deps: &[&str],
    parent: Option<&str>,
    identity: Option<(&str, &str, &str)>,
) {
    let deps_block = if deps.is_empty() {
        "dependencies: []\n".to_string()
    } else {
        let lines: Vec<String> = deps.iter().map(|dep| format!("  - {dep}")).collect();
        format!("dependencies:\n{}\n", lines.join("\n"))
    };
    let parent_block = parent
        .map(|value| format!("parent_task_id: {value}\n"))
        .unwrap_or_default();
    let identity_block = identity
        .map(|(account, source, incarnation)| {
            format!(
                "hodei:\n  schemaVersion: 1\n  identity:\n    account: '{account}'\n    sourceId: '{source}'\n    taskId: '{id}'\n    incarnation: '{incarnation}'\n"
            )
        })
        .unwrap_or_default();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n{deps_block}{parent_block}{identity_block}---\n\n## Description\n\nBody of {id}.\n"
    );
    fs::write(root.join("backlog/tasks").join(file), content).expect("write task");
}

/// Alpha (identity account acme / src-a) and Beta (acme / src-b)
/// with the same TASK-1 id, a shared Beta descendant TASK-5
/// blocking two Alpha tasks, one unknown dependency and one
/// native parent that must never count as a blocker.
fn two_projects(tag: &str) -> (PathBuf, PathBuf) {
    let alpha = unique_project(&format!("{tag}-alpha"));
    let beta = unique_project(&format!("{tag}-beta"));
    write_project(&alpha, "Alpha");
    write_project(&beta, "Beta");
    write_task(
        &alpha,
        "task-1 - Alpha one.md",
        "TASK-1",
        "Alpha one",
        "To Do",
        &[],
        None,
        Some(("acme", "src-a", "a1")),
    );
    write_task(
        &alpha,
        "task-2 - Alpha two.md",
        "TASK-2",
        "Alpha two",
        "To Do",
        &["boards://acme/src-b/TASK-5@s1"],
        None,
        None,
    );
    write_task(
        &alpha,
        "task-3 - Alpha three.md",
        "TASK-3",
        "Alpha three",
        "To Do",
        &["TASK-1", "boards://acme/src-b/TASK-5@s1"],
        None,
        None,
    );
    write_task(
        &alpha,
        "task-4 - Alpha four.md",
        "TASK-4",
        "Alpha four",
        "To Do",
        &["TASK-99"],
        None,
        None,
    );
    write_task(
        &alpha,
        "task-6 - Alpha six.md",
        "TASK-6",
        "Alpha six",
        "To Do",
        &["TASK-1"],
        None,
        None,
    );
    write_task(
        &alpha,
        "task-8 - Alpha eight.md",
        "TASK-8",
        "Alpha eight",
        "To Do",
        &[],
        Some("TASK-1"),
        None,
    );
    write_task(
        &beta,
        "task-1 - Beta one.md",
        "TASK-1",
        "Beta one",
        "To Do",
        &[],
        None,
        Some(("acme", "src-b", "b1")),
    );
    write_task(
        &beta,
        "task-5 - Shared.md",
        "TASK-5",
        "Shared",
        "To Do",
        &[],
        None,
        Some(("acme", "src-b", "s1")),
    );
    write_task(
        &beta,
        "task-7 - Beta seven.md",
        "TASK-7",
        "Beta seven",
        "Done",
        &[],
        None,
        None,
    );
    (alpha, beta)
}

fn run(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("TMPDIR", std::env::temp_dir())
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn run_json(project: &Path, args: &[&str]) -> Value {
    let output = run(project, args);
    assert!(output.status.success(), "{} {:?}", stderr(&output), args);
    serde_json::from_str(&stdout(&output))
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", stdout(&output)))
}

fn list_sources(_project: &Path, alpha: &Path, beta: &Path) -> Vec<String> {
    vec![
        "--source".to_string(),
        alpha.to_string_lossy().into_owned(),
        "--source".to_string(),
        beta.to_string_lossy().into_owned(),
    ]
}

fn snapshot(roots: &[&Path]) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    for root in roots {
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).expect("read dir") {
                let entry = entry.expect("dir entry");
                let path = entry.path();
                let relative = path
                    .strip_prefix(root)
                    .expect("relative")
                    .to_string_lossy()
                    .into_owned();
                if relative.starts_with(".git") || relative.contains("/.git") {
                    continue;
                }
                if path.is_dir() {
                    stack.push(path);
                } else {
                    let key = format!("{}:{relative}", root.file_name().unwrap().to_string_lossy());
                    out.insert(key, fs::read(&path).expect("read bytes"));
                }
            }
        }
    }
    out
}

fn entry<'a>(view: &'a Value, canonical: &str) -> &'a Value {
    view["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["canonicalKey"] == canonical)
        .unwrap_or_else(|| panic!("entry {canonical} missing in {view}"))
}

fn run_git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

#[test]
fn same_id_in_two_projects_stays_distinct_and_link_crosses_to_owner() {
    let (alpha, beta) = two_projects("ac1");
    let sources = list_sources(&alpha, &alpha, &beta);
    let mut args: Vec<&str> = vec!["portfolio", "list"];
    args.extend(sources.iter().map(String::as_str));
    args.push("--json");
    let view = run_json(&alpha, &args);
    assert_eq!(view["coverageStatus"], "complete", "{view}");
    assert_eq!(view["totalItems"], 9, "{view}");

    let alpha_one = entry(&view, "acme/src-a/Alpha/TASK-1@a1");
    let beta_one = entry(&view, "acme/src-b/Beta/TASK-1@b1");
    assert_eq!(alpha_one["title"], "Alpha one");
    assert_eq!(beta_one["title"], "Beta one");
    assert_ne!(alpha_one["canonicalKey"], beta_one["canonicalKey"]);

    // Bare TASK-1 inside Alpha resolves to Alpha's TASK-1 only.
    let three = entry(&view, "local/Alpha/Alpha/TASK-3");
    let bare = three["dependencies"]
        .as_array()
        .expect("deps")
        .iter()
        .find(|dep| dep["written"] == "TASK-1")
        .expect("bare dep");
    assert_eq!(bare["resolvedKey"], "acme/src-a/Alpha/TASK-1@a1", "{bare}");
    // Global link in Alpha resolves to Beta's Shared.
    let two = entry(&view, "local/Alpha/Alpha/TASK-2");
    assert_eq!(
        two["dependencies"][0]["resolvedKey"],
        "acme/src-b/Beta/TASK-5@s1"
    );

    // Open by deep link and by canonical key reaches the owner.
    for link in ["boards://acme/src-b/TASK-1@b1", "acme/src-b/Beta/TASK-1@b1"] {
        let mut open_args: Vec<&str> = vec!["portfolio", "open", link];
        open_args.extend(sources.iter().map(String::as_str));
        open_args.push("--json");
        let opened = run_json(&beta, &open_args);
        assert_eq!(opened["title"], "Beta one", "{opened}");
        assert_eq!(opened["canonicalKey"], "acme/src-b/Beta/TASK-1@b1");
    }

    // Foreign source not requested, wrong incarnation and
    // missing task all answer the same uniform not-found.
    for link in [
        "boards://acme/src-b/TASK-1@b1",
        "acme/src-a/Alpha/TASK-1@zz",
        "acme/src-a/Alpha/TASK-9",
    ] {
        let only_alpha = vec![
            "portfolio",
            "open",
            link,
            "--source",
            alpha.to_str().expect("alpha path"),
            "--json",
        ];
        let output = run(&alpha, &only_alpha);
        assert!(!output.status.success(), "{link} must fail");
        let all = format!("{}{}", stdout(&output), stderr(&output));
        assert!(all.contains("task not found"), "{link}: {all}");
    }
    // Malformed input is distinguishable only as malformed.
    let output = run(&alpha, &["portfolio", "open", "not a link", "--json"]);
    assert!(!output.status.success());
    let all = format!("{}{}", stdout(&output), stderr(&output));
    assert!(all.contains("malformed"), "{all}");

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}

#[test]
fn shared_descendant_counted_once_unknown_never_unblocked_parent_not_blocker() {
    let (alpha, beta) = two_projects("ac2");
    let sources = list_sources(&alpha, &alpha, &beta);
    let mut args: Vec<&str> = vec!["portfolio", "list"];
    args.extend(sources.iter().map(String::as_str));
    args.push("--json");
    let view = run_json(&alpha, &args);

    // Unique blockers across the portfolio: Alpha TASK-1 and
    // Beta Shared (Shared reachable from TASK-2 and TASK-3).
    assert_eq!(view["uniqueBlockerCount"], 2, "{view}");
    let shared = entry(&view, "acme/src-b/Beta/TASK-5@s1");
    assert_eq!(
        shared["unlocks"],
        serde_json::json!(["local/Alpha/Alpha/TASK-2"])
    );
    assert_eq!(view["unlockableCount"], 2, "{view}");
    let pairs: Vec<(String, String)> = view["unlockable"]
        .as_array()
        .expect("unlockable")
        .iter()
        .map(|pair| {
            (
                pair["blockerKey"].as_str().expect("blocker").to_string(),
                pair["dependentKey"]
                    .as_str()
                    .expect("dependent")
                    .to_string(),
            )
        })
        .collect();
    assert_eq!(
        pairs,
        vec![
            (
                "acme/src-a/Alpha/TASK-1@a1".to_string(),
                "local/Alpha/Alpha/TASK-6".to_string()
            ),
            (
                "acme/src-b/Beta/TASK-5@s1".to_string(),
                "local/Alpha/Alpha/TASK-2".to_string()
            ),
        ]
    );

    // TASK-3 transitive blockers: Alpha TASK-1 + Shared, once each.
    let three = entry(&view, "local/Alpha/Alpha/TASK-3");
    assert_eq!(three["state"], "blocked");
    assert_eq!(
        three["transitiveBlockerKeys"]
            .as_array()
            .expect("blockers")
            .len(),
        2
    );

    // Unknown dependency: never ready, never unblocked.
    let four = entry(&view, "local/Alpha/Alpha/TASK-4");
    assert_eq!(four["state"], "unknown", "{four}");
    assert_eq!(four["ready"], false);
    assert_eq!(four["unblocked"], false);
    assert_eq!(four["dependencies"][0]["state"], "not-in-authorized-slice");

    // Native parent is hierarchy, not a blocker.
    let eight = entry(&view, "local/Alpha/Alpha/TASK-8");
    assert_eq!(eight["state"], "open", "{eight}");
    assert_eq!(eight["parentKey"], "acme/src-a/Alpha/TASK-1@a1");
    assert!(eight["ready"].as_bool().expect("ready"));

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}

#[test]
fn down_source_is_partial_useful_and_rebuild_writes_no_byte() {
    let (alpha, beta) = two_projects("ac3");
    let missing = alpha.parent().expect("parent").join("no-such-project");
    let before = snapshot(&[&alpha, &beta]);

    let view = run_json(
        &alpha,
        &[
            "portfolio",
            "list",
            "--source",
            alpha.to_str().expect("alpha"),
            "--source",
            missing.to_str().expect("missing"),
            "--json",
        ],
    );
    assert_eq!(view["coverageStatus"], "partial", "{view}");
    assert_eq!(view["failedSources"], 1);
    // The readable source stays useful; the Beta Shared link is
    // unknown (its source was not requested), never resolved.
    let two = entry(&view, "local/Alpha/Alpha/TASK-2");
    assert_eq!(two["state"], "unknown", "{two}");
    assert_eq!(two["ready"], false);
    assert_eq!(view["totalItems"], 6, "{view}");

    // Rebuild re-derives the index and changes no canonical byte
    // and creates no file in either project.
    let sources = list_sources(&alpha, &alpha, &beta);
    let mut rebuild_args: Vec<&str> = vec!["portfolio", "rebuild"];
    rebuild_args.extend(sources.iter().map(String::as_str));
    rebuild_args.push("--json");
    let rebuilt = run_json(&alpha, &rebuild_args);
    assert_eq!(rebuilt["coverageStatus"], "complete");
    assert_eq!(rebuilt["totalItems"], 9);
    let mut list_args: Vec<&str> = vec!["portfolio", "list"];
    list_args.extend(sources.iter().map(String::as_str));
    list_args.push("--json");
    let listed = run_json(&alpha, &list_args);
    assert_eq!(listed["entries"], rebuilt["entries"]);
    assert_eq!(
        snapshot(&[&alpha, &beta]),
        before,
        "read/rebuild wrote bytes"
    );

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}

#[test]
fn stale_source_keeps_served_revision_and_dependents_stay_unknown() {
    let (alpha, beta) = two_projects("ac3stale");
    run_git(&beta, &["init", "-q", "-b", "main"]);
    run_git(&beta, &["config", "user.name", "Hodei Test"]);
    run_git(&beta, &["config", "user.email", "test@example.invalid"]);
    run_git(&beta, &["add", "-A"]);
    run_git(
        &beta,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );
    let head = run_git(&beta, &["rev-parse", "HEAD"]);
    assert_eq!(head.len(), 40);

    let now = 2_000_000;
    let fresh_alpha = hodei_boards::portfolio::load_source_input(&alpha, now - 10);
    let stale_beta = hodei_boards::portfolio::load_source_input(&beta, 100);
    let view = hodei_boards_core::build_portfolio_view(
        &[fresh_alpha, stale_beta],
        &WorkFilter::default(),
        now,
        Some(DEFAULT_MAX_SOURCE_AGE_SECS),
    );
    assert_eq!(view.coverage_status, "partial");
    let coverage_beta = view
        .sources
        .iter()
        .find(|cov| cov.source_id.as_deref() == Some("src-b"))
        .expect("beta coverage");
    assert_eq!(coverage_beta.state, "stale");
    assert!(coverage_beta.stale);
    let revision = coverage_beta
        .revision
        .as_ref()
        .expect("served revision kept");
    assert_eq!(revision.kind, "git-sha");
    assert_eq!(revision.value, head);
    // Alpha tasks stay listed; the link into stale Beta is
    // unknown-source, never resolved-completed.
    let two = view
        .entries
        .iter()
        .find(|entry| entry.task_id == "TASK-2")
        .expect("alpha task 2");
    assert_eq!(two.state, hodei_boards_core::ENTRY_UNKNOWN);
    assert_eq!(
        two.dependencies[0].state,
        hodei_boards_core::DEP_UNKNOWN_SOURCE
    );
    assert!(!two.unblocked && !two.ready);

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}

fn entries_by_task_id<'a>(view: &'a Value, task_id: &str) -> Vec<&'a Value> {
    view["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .filter(|entry| entry["taskId"] == task_id)
        .collect()
}

#[test]
fn cycle_and_self_dependency_list_blocked_without_self_counting_or_unlocking() {
    let root = unique_project("cycle");
    write_project(&root, "Cycle");
    write_task(
        &root,
        "task-20 - Cycle X.md",
        "TASK-20",
        "Cycle X",
        "To Do",
        &["TASK-21"],
        None,
        None,
    );
    write_task(
        &root,
        "task-21 - Cycle Y.md",
        "TASK-21",
        "Cycle Y",
        "To Do",
        &["TASK-20"],
        None,
        None,
    );
    write_task(
        &root,
        "task-22 - Self dep.md",
        "TASK-22",
        "Self dep",
        "To Do",
        &["TASK-22"],
        None,
        None,
    );
    write_task(
        &root,
        "task-30 - Healthy dependent.md",
        "TASK-30",
        "Healthy dependent",
        "To Do",
        &["TASK-31"],
        None,
        None,
    );
    write_task(
        &root,
        "task-31 - Healthy blocker.md",
        "TASK-31",
        "Healthy blocker",
        "To Do",
        &[],
        None,
        None,
    );

    // The list terminates (run_json would hang/fail otherwise).
    let view = run_json(&root, &["portfolio", "list", "--json"]);
    let x = entries_by_task_id(&view, "TASK-20")[0].clone();
    let y = entries_by_task_id(&view, "TASK-21")[0].clone();
    let selfish = entries_by_task_id(&view, "TASK-22")[0].clone();
    assert_eq!(x["state"], "blocked", "{x}");
    assert_eq!(y["state"], "blocked", "{y}");
    assert_eq!(selfish["state"], "blocked", "{selfish}");
    assert_eq!(
        x["transitiveBlockerKeys"],
        serde_json::json!([y["canonicalKey"].clone()]),
        "{x}"
    );
    assert_eq!(
        y["transitiveBlockerKeys"],
        serde_json::json!([x["canonicalKey"].clone()]),
        "{y}"
    );
    assert_eq!(
        selfish["transitiveBlockerKeys"],
        serde_json::json!([]),
        "{selfish}"
    );
    assert_eq!(
        selfish["dependencies"][0]["resolvedKey"], selfish["canonicalKey"],
        "{selfish}"
    );
    assert_eq!(selfish["ready"], false);
    assert_eq!(selfish["unblocked"], false);
    // Union {Y, X, healthy blocker}: nobody counts itself, the
    // self-dependent task contributes no blocker at all.
    assert_eq!(view["uniqueBlockerCount"], 3, "{view}");
    let pairs: Vec<(String, String)> = view["unlockable"]
        .as_array()
        .expect("unlockable")
        .iter()
        .map(|pair| {
            (
                pair["blockerKey"].as_str().expect("blocker").to_string(),
                pair["dependentKey"]
                    .as_str()
                    .expect("dependent")
                    .to_string(),
            )
        })
        .collect();
    let healthy_blocker = entries_by_task_id(&view, "TASK-31")[0]["canonicalKey"]
        .as_str()
        .expect("healthy blocker key")
        .to_string();
    let healthy_dependent = entries_by_task_id(&view, "TASK-30")[0]["canonicalKey"]
        .as_str()
        .expect("healthy dependent key")
        .to_string();
    assert_eq!(
        pairs,
        vec![(healthy_blocker, healthy_dependent)],
        "cycle pairs must never be unlockable: {view}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn dirty_git_source_is_partial_with_dirty_revision_and_new_content_served() {
    let gamma = unique_project("dirty");
    write_project(&gamma, "Gamma");
    write_task(
        &gamma,
        "task-1 - G one.md",
        "TASK-1",
        "G one",
        "To Do",
        &[],
        None,
        Some(("acme", "src-g", "g1")),
    );
    run_git(&gamma, &["init", "-q", "-b", "main"]);
    run_git(&gamma, &["config", "user.name", "Hodei Test"]);
    run_git(&gamma, &["config", "user.email", "test@example.invalid"]);
    run_git(&gamma, &["add", "-A"]);
    run_git(
        &gamma,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );
    let head = run_git(&gamma, &["rev-parse", "HEAD"]);

    let clean = run_json(&gamma, &["portfolio", "list", "--json"]);
    assert_eq!(clean["coverageStatus"], "complete", "{clean}");
    assert_eq!(clean["sources"][0]["dirty"], false, "{clean}");
    assert_eq!(clean["sources"][0]["revision"]["value"], head, "{clean}");
    assert_ne!(clean["sources"][0]["revision"]["dirty"], true, "{clean}");

    // Uncommitted modification plus a brand-new task file: the
    // new content is served, but never declared as contained
    // in HEAD — the revision is HEAD with dirty=true and
    // coverage is partial.
    write_task(
        &gamma,
        "task-1 - G one.md",
        "TASK-1",
        "G one RETITLED",
        "To Do",
        &[],
        None,
        Some(("acme", "src-g", "g1")),
    );
    write_task(
        &gamma,
        "task-2 - G two.md",
        "TASK-2",
        "G two uncommitted",
        "To Do",
        &[],
        None,
        None,
    );
    let dirty_view = run_json(&gamma, &["portfolio", "list", "--json"]);
    assert_eq!(dirty_view["coverageStatus"], "partial", "{dirty_view}");
    assert_eq!(dirty_view["partial"], true, "{dirty_view}");
    assert_eq!(dirty_view["failedSources"], 0, "{dirty_view}");
    assert_eq!(dirty_view["totalItems"], 2, "{dirty_view}");
    let source = &dirty_view["sources"][0];
    assert_eq!(source["state"], "ok", "{source}");
    assert_eq!(source["dirty"], true, "{source}");
    assert_eq!(source["revision"]["value"], head, "{source}");
    assert_eq!(source["revision"]["dirty"], true, "{source}");
    let retitled = entry(&dirty_view, "acme/src-g/Gamma/TASK-1@g1");
    assert_eq!(retitled["title"], "G one RETITLED", "{retitled}");
    assert_eq!(retitled["revision"]["dirty"], true, "{retitled}");
    assert_eq!(retitled["revision"]["value"], head, "{retitled}");
    assert_eq!(
        entries_by_task_id(&dirty_view, "TASK-2").len(),
        1,
        "{dirty_view}"
    );

    let _ = fs::remove_dir_all(&gamma);
}

#[test]
fn tasks_path_replaced_by_file_is_unavailable_partial_keeping_head() {
    let (alpha, beta) = two_projects("corpusfile");
    run_git(&beta, &["init", "-q", "-b", "main"]);
    run_git(&beta, &["config", "user.name", "Hodei Test"]);
    run_git(&beta, &["config", "user.email", "test@example.invalid"]);
    run_git(&beta, &["add", "-A"]);
    run_git(
        &beta,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );
    let head = run_git(&beta, &["rev-parse", "HEAD"]);

    // The corpus directory is replaced by a regular file: the
    // source must degrade to unavailable (partial coverage,
    // failedSources >= 1, HEAD kept), never a silent complete
    // view with zero items. Alpha stays useful.
    fs::remove_dir_all(beta.join("backlog/tasks")).expect("remove tasks dir");
    fs::write(beta.join("backlog/tasks"), "not a directory\n").expect("write file");
    let sources = list_sources(&alpha, &alpha, &beta);
    let mut args: Vec<&str> = vec!["portfolio", "list"];
    args.extend(sources.iter().map(String::as_str));
    args.push("--json");
    let view = run_json(&alpha, &args);
    assert_eq!(view["coverageStatus"], "partial", "{view}");
    assert_eq!(view["failedSources"], 1, "{view}");
    assert_eq!(view["totalItems"], 6, "{view}");
    // Without a legible corpus the source is named by its
    // local scope (no portable identity can be read from a
    // file), so locate it by its unavailable state.
    let beta_coverage = view["sources"]
        .as_array()
        .expect("sources")
        .iter()
        .find(|source| source["state"] == "unavailable")
        .expect("beta coverage");
    assert_eq!(beta_coverage["state"], "unavailable", "{beta_coverage}");
    assert_eq!(beta_coverage["visibleItems"], 0, "{beta_coverage}");
    assert_eq!(beta_coverage["revision"]["value"], head, "{beta_coverage}");

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}

#[test]
fn future_view_instant_declares_stale_through_cli_now() {
    // Wired freshness: sources are observed at load time and
    // --now fixes the view instant, so a view far in the
    // future over --max-age declares the source stale for
    // real instead of silently fresh with age zero.
    let (alpha, _beta) = two_projects("futurenow");
    let fresh = run_json(&alpha, &["portfolio", "list", "--json"]);
    assert_eq!(fresh["coverageStatus"], "complete", "{fresh}");
    assert_eq!(fresh["totalItems"], 6, "{fresh}");

    let future = run_json(
        &alpha,
        &[
            "portfolio",
            "list",
            "--json",
            "--now",
            "2000000000",
            "--max-age",
            "300",
        ],
    );
    assert_eq!(future["coverageStatus"], "unknown", "{future}");
    assert_eq!(future["partial"], true, "{future}");
    assert_eq!(future["totalItems"], 0, "{future}");
    let source = &future["sources"][0];
    assert_eq!(source["state"], "stale", "{source}");
    assert_eq!(source["stale"], true, "{source}");
    let age = source["ageSeconds"].as_i64().expect("age seconds");
    assert!(age > 300, "age must exceed the threshold: {source}");

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&_beta);
}

#[test]
fn exact_duplicate_key_open_is_uniform_not_found_and_edit_writes_nothing() {
    let dup = unique_project("dupkey");
    write_project(&dup, "Dup");
    write_task(
        &dup,
        "task-1 - Dup A.md",
        "TASK-1",
        "Dup A",
        "To Do",
        &[],
        None,
        Some(("acme", "src-dup", "d1")),
    );
    write_task(
        &dup,
        "task-1 - Dup B.md",
        "TASK-1",
        "Dup B",
        "Done",
        &[],
        None,
        Some(("acme", "src-dup", "d1")),
    );
    let before = snapshot(&[&dup]);

    let view = run_json(&dup, &["portfolio", "list", "--json"]);
    assert_eq!(entries_by_task_id(&view, "TASK-1").len(), 2, "{view}");

    let duplicate = run(
        &dup,
        &["portfolio", "open", "acme/src-dup/Dup/TASK-1@d1", "--json"],
    );
    assert!(!duplicate.status.success(), "duplicate open must fail");
    let duplicate_all = format!("{}{}", stdout(&duplicate), stderr(&duplicate));
    assert!(duplicate_all.contains("task not found"), "{duplicate_all}");
    assert!(!duplicate_all.contains("Dup A"), "{duplicate_all}");
    assert!(!duplicate_all.contains("Dup B"), "{duplicate_all}");

    let missing = run(
        &dup,
        &["portfolio", "open", "acme/src-dup/Dup/TASK-9@d1", "--json"],
    );
    let missing_all = format!("{}{}", stdout(&missing), stderr(&missing));
    assert_eq!(duplicate_all, missing_all, "duplicate open must be uniform");

    let edit = run(
        &dup,
        &[
            "portfolio",
            "edit",
            "acme/src-dup/Dup/TASK-1@d1",
            "--status",
            "In Progress",
            "--json",
        ],
    );
    assert!(!edit.status.success(), "duplicate edit must fail");

    assert_eq!(snapshot(&[&dup]), before, "read/open/edit wrote bytes");

    let _ = fs::remove_dir_all(&dup);
}

#[test]
fn edit_through_portfolio_uses_owner_service_and_returns_receipt() {
    let (alpha, beta) = two_projects("ac4");
    let sources = list_sources(&alpha, &alpha, &beta);
    let beta_before = snapshot(&[&beta]);
    let before = snapshot(&[&alpha, &beta]);

    let mut list_args: Vec<&str> = vec!["portfolio", "list"];
    list_args.extend(sources.iter().map(String::as_str));
    list_args.push("--json");
    let view = run_json(&alpha, &list_args);
    let target = entry(&view, "acme/src-a/Alpha/TASK-1@a1");
    let observed = target["fileRevision"]
        .as_str()
        .expect("file revision")
        .to_string();

    let mut edit_args: Vec<&str> = vec![
        "portfolio",
        "edit",
        "acme/src-a/Alpha/TASK-1@a1",
        "--status",
        "In Progress",
        "--expected-revision",
        &observed,
    ];
    edit_args.extend(sources.iter().map(String::as_str));
    edit_args.push("--json");
    let report = run_json(&alpha, &edit_args);
    assert_eq!(
        report["canonicalKey"], "acme/src-a/Alpha/TASK-1@a1",
        "{report}"
    );
    assert_eq!(report["taskId"], "TASK-1");
    assert_eq!(report["status"], "In Progress");
    assert!(report["receiptId"]
        .as_str()
        .expect("receipt")
        .starts_with("rcpt-"));
    assert_eq!(report["revision"], report["fileRevision"]);
    assert_ne!(report["fileRevision"], observed);

    // Only the owning file changed; Beta is byte-identical and
    // no new file appeared anywhere.
    assert_eq!(snapshot(&[&beta]), beta_before);
    let after = snapshot(&[&alpha, &beta]);
    assert_eq!(after.len(), before.len(), "edit created or removed files");
    for (path, bytes) in &before {
        if path.contains("task-1 - Alpha") {
            continue;
        }
        assert_eq!(after.get(path), Some(bytes), "unexpected change: {path}");
    }
    let edited =
        fs::read_to_string(alpha.join("backlog/tasks/task-1 - Alpha one.md")).expect("edited file");
    assert!(edited.contains("status: In Progress"), "{edited}");

    // Stale expected revision: refused, nothing written.
    let stale_before = snapshot(&[&alpha, &beta]);
    let mut stale_args: Vec<&str> = vec![
        "portfolio",
        "edit",
        "acme/src-a/Alpha/TASK-1@a1",
        "--status",
        "Done",
        "--expected-revision",
        &observed,
    ];
    stale_args.extend(sources.iter().map(String::as_str));
    stale_args.push("--json");
    let output = run(&alpha, &stale_args);
    assert!(!output.status.success(), "stale edit must fail");
    assert_eq!(snapshot(&[&alpha, &beta]), stale_before);

    // Link into a source that was not requested: uniform
    // not-found, nothing written.
    let output = run(
        &alpha,
        &[
            "portfolio",
            "edit",
            "boards://acme/src-b/TASK-1@b1",
            "--status",
            "Done",
            "--source",
            alpha.to_str().expect("alpha"),
            "--json",
        ],
    );
    assert!(!output.status.success());
    let all = format!("{}{}", stdout(&output), stderr(&output));
    assert!(all.contains("task not found"), "{all}");
    assert_eq!(snapshot(&[&alpha, &beta]), stale_before);

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}

async fn start_server(state: LocalApiState) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("listener");
    let address = listener.local_addr().expect("address");
    let app = router(state);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    address
}

fn http_request(
    address: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> (u16, String) {
    use std::io::{Read, Write};
    let mut stream = std::net::TcpStream::connect(address).expect("connect");
    let payload = body.unwrap_or_default();
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
    stream.write_all(request.as_bytes()).expect("write");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read");
    let (head, body) = response
        .split_once("\r\n\r\n")
        .unwrap_or((response.as_str(), ""));
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    (status, body.to_string())
}

/// Removes wall-clock freshness fields so CLI and API views built
/// a second apart compare on everything else (same engine, same
/// authorized data).
fn strip_clock_fields(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("observedAtUnix");
            map.remove("ageSeconds");
            for child in map.values_mut() {
                strip_clock_fields(child);
            }
        }
        Value::Array(items) => {
            for child in items {
                strip_clock_fields(child);
            }
        }
        _ => {}
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn api_and_cli_return_the_same_authorized_portfolio() {
    let (alpha, _beta) = two_projects("ac5");
    let project = ProjectContext::open(&alpha).expect("project");
    let state = LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST));
    let address = start_server(state).await;

    let (status, body) = http_request(address, "GET", "/api/work/portfolio", None);
    assert_eq!(status, 200, "{body}");
    let mut api_view: Value = serde_json::from_str(&body).expect("api json");

    let mut cli_view = run_json(&alpha, &["portfolio", "list", "--json"]);
    strip_clock_fields(&mut api_view);
    strip_clock_fields(&mut cli_view);
    assert_eq!(api_view, cli_view, "API and CLI portfolios diverge");

    // Editing through the API routes to the same owner service
    // and returns its receipt; the CLI then sees the same state.
    let target = entry(&api_view, "acme/src-a/Alpha/TASK-1@a1");
    let observed = target["fileRevision"]
        .as_str()
        .expect("file revision")
        .to_string();
    let payload = serde_json::json!({
        "link": "acme/src-a/Alpha/TASK-1@a1",
        "status": "In Progress",
        "expectedRevision": observed,
    })
    .to_string();
    let (status, body) = http_request(address, "POST", "/api/work/portfolio/edit", Some(&payload));
    assert_eq!(status, 200, "{body}");
    let report: Value = serde_json::from_str(&body).expect("report json");
    assert!(report["receiptId"]
        .as_str()
        .expect("receipt")
        .starts_with("rcpt-"));
    assert_ne!(report["fileRevision"], observed);

    let after = run_json(&alpha, &["portfolio", "list", "--json"]);
    let edited = entry(&after, "acme/src-a/Alpha/TASK-1@a1");
    assert_eq!(edited["status"], "In Progress");
    assert_eq!(edited["fileRevision"], report["fileRevision"]);

    // Foreign shell scope: empty unknown-coverage view, never
    // the opened project's tasks; restoring scope restores data.
    let (status, shell_body) = http_request(address, "GET", "/api/work/shell?actor=alice", None);
    assert_eq!(status, 200, "{shell_body}");
    let shell: Value = serde_json::from_str(&shell_body).expect("shell json");
    let switch = serde_json::json!({
        "account": "other-tenant", "projectId": "proj-b",
        "sourceId": "src-b", "actor": "alice",
    })
    .to_string();
    let (status, _) = http_request(address, "POST", "/api/work/scope", Some(&switch));
    assert_eq!(status, 200);
    let (status, body) = http_request(address, "GET", "/api/work/portfolio", None);
    assert_eq!(status, 200, "{body}");
    let foreign: Value = serde_json::from_str(&body).expect("foreign json");
    assert_eq!(foreign["totalItems"], 0, "{foreign}");
    assert_eq!(foreign["coverageStatus"], "unknown");
    assert!(!body.contains("Alpha one"), "{body}");

    let restore = serde_json::json!({
        "account": shell["scope"]["account"],
        "projectId": shell["scope"]["projectId"],
        "sourceId": shell["scope"]["sourceId"],
        "actor": "alice",
    })
    .to_string();
    let (status, _) = http_request(address, "POST", "/api/work/scope", Some(&restore));
    assert_eq!(status, 200);
    let (status, body) = http_request(address, "GET", "/api/work/portfolio", None);
    assert_eq!(status, 200, "{body}");
    let restored: Value = serde_json::from_str(&body).expect("restored json");
    assert_eq!(restored["totalItems"], 6, "{restored}");

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&_beta);
}
