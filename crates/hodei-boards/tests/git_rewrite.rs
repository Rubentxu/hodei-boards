//! Integration tests for HDB-82 (DIST-GIT4): amend, multi-commit
//! rebase and squash rewrites conserved from real `post-rewrite`
//! hook events over temporary Git repositories, evidence bound to
//! a superseded revision signalling `needs-revalidation` with its
//! history preserved, and hookless divergence detected without
//! invented equivalences or deleted references.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb82-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("create temp dir");
    root
}

fn make_project(root: &Path) {
    for dir in ["backlog/tasks", "backlog/drafts"] {
        fs::create_dir_all(root.join(dir)).expect("project dirs");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"Rewrite Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: false\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
}

fn write_task(root: &Path) {
    let content = "---\nid: TASK-1\ntitle: Rewrite Work\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nRewrite body.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Rewrite criterion holds\n<!-- AC:END -->\n";
    fs::write(root.join("backlog/tasks/task-1 - Rewrite Work.md"), content).expect("write task");
}

fn isolated(command: &mut Command) -> &mut Command {
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
}

/// Git with hooks disabled: arranges history without managed events.
fn git_setup(project: &Path, args: &[&str]) -> Output {
    let mut command = Command::new("git");
    command
        .current_dir(project)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args);
    isolated(&mut command).output().expect("run git setup")
}

fn git_setup_ok(project: &Path, args: &[&str]) {
    assert_success(&git_setup(project, args), &format!("git setup {args:?}"));
}

/// Git with the real local hook chain: the scenario under test.
fn git_real_env(project: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new("git");
    command
        .current_dir(project)
        .args(["-c", "commit.gpgsign=false"])
        .args(args);
    for (key, value) in env {
        command.env(key, value);
    }
    isolated(&mut command).output().expect("run git")
}

fn git_real_ok(project: &Path, args: &[&str]) -> Output {
    let output = git_real_env(project, args, &[]);
    assert_success(&output, &format!("git {args:?}"));
    output
}

fn assert_success(output: &Output, what: &str) {
    assert!(
        output.status.success(),
        "{what} failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_text(project: &Path, args: &[&str]) -> String {
    let output = git_setup(project, args);
    assert_success(&output, &format!("git {args:?}"));
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn init_repository(project: &Path) {
    git_setup_ok(project, &["init", "-q", "-b", "main"]);
    git_setup_ok(project, &["config", "user.name", "Hodei Test"]);
    git_setup_ok(project, &["config", "user.email", "test@example.invalid"]);
    fs::write(project.join("f.txt"), "base\n").expect("base file");
    git_setup_ok(project, &["add", "-A"]);
    git_setup_ok(
        project,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );
}

fn commit_real(project: &Path, file: &str, content: &str, message: &str) {
    fs::write(project.join(file), content).expect("write change");
    git_real_ok(project, &["add", file]);
    git_real_ok(project, &["commit", "-q", "-m", message]);
}

fn run(project: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE")
        .env("NO_COLOR", "1")
        .args(args);
    isolated(&mut command).output().expect("run hodei-boards")
}

fn run_ok(project: &Path, args: &[&str]) -> Value {
    let output = run(project, args);
    assert!(
        output.status.success(),
        "args {args:?}: {}\n{}",
        stdout(&output),
        stderr(&output)
    );
    serde_json::from_str(&stdout(&output)).expect("JSON output")
}

fn run_ok_text(project: &Path, args: &[&str]) -> String {
    let output = run(project, args);
    assert!(
        output.status.success(),
        "args {args:?}: {}\n{}",
        stdout(&output),
        stderr(&output)
    );
    stdout(&output)
}

/// Commits whatever the first binary open migrated in the project
/// config, so later rebases start from a clean tree. Setup-only
/// (hooks disabled): it registers no links.
fn settle_config(project: &Path) {
    if git_text(project, &["status", "--porcelain"]).is_empty() {
        return;
    }
    git_setup_ok(project, &["add", "-A"]);
    git_setup_ok(
        project,
        &[
            "commit",
            "-q",
            "--no-verify",
            "-m",
            "chore: settle migrated config",
        ],
    );
}

fn install_hooks(project: &Path) {
    let install = run(project, &["hooks", "install"]);
    assert!(
        install.status.success(),
        "hooks install: {}",
        stderr(&install)
    );
}

fn reconcile(project: &Path) -> Value {
    run_ok(project, &["hooks", "reconcile", "--json"])
}

fn pairs_by_old(report: &Value) -> Vec<(String, String)> {
    report["rewrites"]
        .as_array()
        .expect("rewrites array")
        .iter()
        .map(|pair| {
            (
                pair["oldCommit"].as_str().expect("oldCommit").to_string(),
                pair["newCommit"].as_str().expect("newCommit").to_string(),
            )
        })
        .collect()
}

fn assert_pair(report: &Value, old: &str, new: &str) {
    let pairs = pairs_by_old(report);
    assert!(
        pairs
            .iter()
            .any(|pair| pair == &(old.to_string(), new.to_string())),
        "pair {old} -> {new} conserved in {pairs:?}"
    );
}

fn links_with<'a>(report: &'a Value, predicate: impl Fn(&Value) -> bool) -> Vec<Value> {
    report["links"]
        .as_array()
        .expect("links array")
        .iter()
        .filter(|link| predicate(link))
        .cloned()
        .collect()
}

fn evidence_list(project: &Path) -> Value {
    run_ok(project, &["task", "evidence", "list", "TASK-1", "--json"])
}

fn support_by_producer<'a>(group: &'a Value, producer: &str) -> &'a Value {
    group["supports"]
        .as_array()
        .expect("supports")
        .iter()
        .find(|support| support["record"]["producer"] == json!(producer))
        .unwrap_or_else(|| panic!("support by {producer} in {group}"))
}

fn add_evidence(project: &Path, producer: &str, code_revision: &str) -> Value {
    run_ok(
        project,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            producer,
            "--method",
            "cmd:true",
            "--run",
            "true",
            "--code-revision",
            code_revision,
            "--json",
        ],
    )
}

#[test]
fn amend_rebase_and_squash_conserve_origin_and_destination() {
    let root = unique_dir("pairs");
    let repo = root.join("project");
    fs::create_dir_all(&repo).expect("repo dir");
    make_project(&repo);
    init_repository(&repo);
    install_hooks(&repo);
    settle_config(&repo);

    // Amend: one pair, and both sides stay linked as commits.
    commit_real(&repo, "b.txt", "b1\n", "feat: b");
    let old_b = git_text(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("b.txt"), "b2\n").expect("amend change");
    git_real_ok(&repo, &["add", "b.txt"]);
    git_real_ok(&repo, &["commit", "-q", "--amend", "-m", "feat: b amended"]);
    let new_b = git_text(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(old_b, new_b);
    let report = reconcile(&repo);
    assert_pair(&report, &old_b, &new_b);
    let amend_links: Vec<Value> = links_with(&report, |link| {
        link["kind"] == "rewrite" && link["rewriteCommand"] == "amend"
    });
    assert_eq!(amend_links.len(), 1, "one amend rewrite link: {report}");
    for sha in [&old_b, &new_b] {
        let found: Vec<Value> = links_with(&report, |link| {
            link["kind"] == "commit" && link["commit"] == json!(sha)
        });
        assert_eq!(found.len(), 1, "commit {sha} linked once: {report}");
    }
    let pairs_once = pairs_by_old(&report);
    let report = reconcile(&repo);
    assert_eq!(pairs_by_old(&report), pairs_once, "reconcile is idempotent");

    // Rebase of three commits onto an advanced main: each pair.
    git_real_ok(&repo, &["checkout", "-q", "-b", "feature-x"]);
    commit_real(&repo, "d.txt", "d1\n", "feat: d");
    commit_real(&repo, "e.txt", "e1\n", "feat: e");
    commit_real(&repo, "g.txt", "g1\n", "feat: g");
    let olds = [
        git_text(&repo, &["rev-parse", "HEAD~2"]),
        git_text(&repo, &["rev-parse", "HEAD~1"]),
        git_text(&repo, &["rev-parse", "HEAD"]),
    ];
    git_real_ok(&repo, &["checkout", "-q", "main"]);
    commit_real(&repo, "h.txt", "h1\n", "main: advance");
    git_real_ok(&repo, &["checkout", "-q", "feature-x"]);
    git_real_ok(&repo, &["rebase", "main"]);
    let news = [
        git_text(&repo, &["rev-parse", "HEAD~2"]),
        git_text(&repo, &["rev-parse", "HEAD~1"]),
        git_text(&repo, &["rev-parse", "HEAD"]),
    ];
    for (old, new) in olds.iter().zip(news.iter()) {
        assert_ne!(old, new);
    }
    let report = reconcile(&repo);
    for (old, new) in olds.iter().zip(news.iter()) {
        assert_pair(&report, old, new);
    }
    let rebase_links: Vec<Value> = links_with(&report, |link| {
        link["kind"] == "rewrite" && link["rewriteCommand"] == "rebase"
    });
    assert!(
        rebase_links.iter().any(|link| link["rewrites"]
            .as_array()
            .is_some_and(|pairs| pairs.len() == 3)),
        "the three-commit rebase is one captured occurrence: {rebase_links:?}"
    );
    // Superseded origins stay linked (history), now annotated.
    for old in &olds {
        let found: Vec<Value> = links_with(&report, |link| {
            link["kind"] == "commit" && link["commit"] == json!(old)
        });
        assert_eq!(found.len(), 1, "superseded {old} preserved: {report}");
        assert!(
            found[0]["diagnostics"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item
                    .as_str()
                    .is_some_and(|text| text.contains("superseded by captured rewrite")))),
            "supersession annotated: {found:?}"
        );
    }

    // Squash of three commits: several origins, one destination.
    commit_real(&repo, "s1.txt", "s1\n", "S1");
    commit_real(&repo, "s2.txt", "s2\n", "S2");
    commit_real(&repo, "s3.txt", "s3\n", "S3");
    let squash_olds = [
        git_text(&repo, &["rev-parse", "HEAD~2"]),
        git_text(&repo, &["rev-parse", "HEAD~1"]),
        git_text(&repo, &["rev-parse", "HEAD"]),
    ];
    let editor = root.join("seq-editor.sh");
    fs::write(
        &editor,
        "#!/bin/sh\nawk '/^pick / { n++; if (n > 1) sub(/^pick/, \"squash\") } { print }' \"$1\" > \"$1.hdb-tmp\" && mv \"$1.hdb-tmp\" \"$1\"\n",
    )
    .expect("sequence editor");
    fs::set_permissions(&editor, fs::Permissions::from_mode(0o755)).expect("chmod editor");
    let editor_text = editor.to_string_lossy().into_owned();
    let rebase = git_real_env(
        &repo,
        &["rebase", "-i", "HEAD~3"],
        &[
            ("GIT_SEQUENCE_EDITOR", editor_text.as_str()),
            ("GIT_EDITOR", "true"),
        ],
    );
    assert_success(&rebase, "squash rebase");
    let squashed = git_text(&repo, &["rev-parse", "HEAD"]);
    let report = reconcile(&repo);
    let pairs = pairs_by_old(&report);
    for old in &squash_olds {
        assert_pair(&report, old, &squashed);
    }
    // Intermediate amend pairs behind the squash are conserved too;
    // the final rebase event itself reports all three origins
    // against the one destination.
    let into_final = pairs
        .iter()
        .filter(|pair| pair.1 == squashed && squash_olds.contains(&pair.0))
        .count();
    assert_eq!(
        into_final, 3,
        "three origins against one destination: {pairs:?}"
    );
    let pairs_twice = pairs_by_old(&report);
    let report = reconcile(&repo);
    assert_eq!(
        pairs_by_old(&report),
        pairs_twice,
        "squash pairs idempotent"
    );
}

#[test]
fn evidence_on_superseded_revision_needs_revalidation_and_is_preserved() {
    let root = unique_dir("evidence");
    let repo = root.join("project");
    fs::create_dir_all(&repo).expect("repo dir");
    make_project(&repo);
    write_task(&repo);
    init_repository(&repo);
    install_hooks(&repo);

    commit_real(&repo, "code.txt", "v1\n", "feat: v1");
    let old_rev = git_text(&repo, &["rev-parse", "HEAD"]);
    let pass = add_evidence(&repo, "producer-rewrite", &old_rev);
    assert_eq!(pass["codeRevision"], json!(old_rev));

    let report = evidence_list(&repo);
    let group = &report["criteria"][0];
    assert_eq!(group["fulfilledByVerifiedSupport"], json!(true));
    let support = support_by_producer(group, "producer-rewrite");
    assert_eq!(support["derivedState"], json!("verified"));
    assert!(support.get("rewriteStatus").is_none(), "{support}");
    let record_before = support["record"].clone();

    // Amend the very revision the evidence ran against, reconcile
    // the captured rewrite, and read the evidence again.
    fs::write(repo.join("code.txt"), "v2\n").expect("amend change");
    git_real_ok(&repo, &["add", "code.txt"]);
    git_real_ok(
        &repo,
        &["commit", "-q", "--amend", "-m", "feat: v1 amended"],
    );
    let new_rev = git_text(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(old_rev, new_rev);
    let reconciled = reconcile(&repo);
    assert_pair(&reconciled, &old_rev, &new_rev);

    let report = evidence_list(&repo);
    assert!(
        report["rewrites"].as_array().is_some_and(|pairs| {
            pairs.iter().any(|pair| {
                pair["oldCommit"] == json!(old_rev) && pair["newCommit"] == json!(new_rev)
            })
        }),
        "report states the captured pair: {report}"
    );
    let group = &report["criteria"][0];
    assert_eq!(
        group["fulfilledByVerifiedSupport"],
        json!(false),
        "superseded evidence accredits nothing current: {report}"
    );
    let support = support_by_producer(group, "producer-rewrite");
    assert_eq!(support["derivedState"], json!("needs-revalidation"));
    assert_eq!(support["rewriteStatus"], json!("superseded"));
    assert_eq!(support["supersededBy"], json!(new_rev));
    assert_eq!(
        support["record"], record_before,
        "the record is preserved verbatim as history"
    );
    assert_eq!(support["record"]["codeRevision"], json!(old_rev));
    let plain = run_ok_text(&repo, &["task", "evidence", "list", "TASK-1"]);
    assert!(plain.contains("state=needs-revalidation"), "{plain}");
    assert!(
        plain.contains(&format!("superseded-by={new_rev}")),
        "{plain}"
    );

    // A fresh validation against the rewritten revision accredits
    // again; the superseded record stays beside it untouched.
    add_evidence(&repo, "producer-renewed", &new_rev);
    let report = evidence_list(&repo);
    let group = &report["criteria"][0];
    assert_eq!(group["fulfilledByVerifiedSupport"], json!(true));
    let renewed = support_by_producer(group, "producer-renewed");
    assert_eq!(renewed["derivedState"], json!("verified"));
    assert_eq!(renewed["rewriteStatus"], json!("current"));
    let stale = support_by_producer(group, "producer-rewrite");
    assert_eq!(stale["derivedState"], json!("needs-revalidation"));
    assert_eq!(stale["record"], record_before);
}

#[test]
fn without_hook_rewrite_divergence_is_detected_without_inventing() {
    let root = unique_dir("nohook");
    let repo = root.join("project");
    fs::create_dir_all(&repo).expect("repo dir");
    make_project(&repo);
    write_task(&repo);
    init_repository(&repo);
    install_hooks(&repo);

    commit_real(&repo, "a.txt", "a1\n", "feat: a");
    let old_rev = git_text(&repo, &["rev-parse", "HEAD"]);
    add_evidence(&repo, "producer-nohook", &old_rev);
    let report = reconcile(&repo);
    let found: Vec<Value> = links_with(&report, |link| link["commit"] == json!(old_rev));
    assert_eq!(found.len(), 1, "registered with hook: {report}");
    assert_eq!(found[0]["pending"], json!(false));
    assert!(pairs_by_old(&report).is_empty(), "{report}");

    // No hook from here on: remove the managed chain, then amend.
    let uninstall = run(&repo, &["hooks", "uninstall"]);
    assert!(
        uninstall.status.success(),
        "hooks uninstall: {}",
        stderr(&uninstall)
    );
    assert!(
        !repo.join(".git/hooks/post-rewrite").exists(),
        "managed post-rewrite hook is gone"
    );
    fs::write(repo.join("a.txt"), "a2\n").expect("amend change");
    git_real_ok(&repo, &["add", "a.txt"]);
    git_real_ok(&repo, &["commit", "-q", "--amend", "-m", "feat: a amended"]);
    let new_rev = git_text(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(old_rev, new_rev);

    let report = reconcile(&repo);
    assert!(
        pairs_by_old(&report).is_empty(),
        "no equivalence is invented without a captured rewrite: {report}"
    );
    let rewrite_links: Vec<Value> = links_with(&report, |link| link["kind"] == "rewrite");
    assert!(rewrite_links.is_empty(), "{report}");
    let found: Vec<Value> = links_with(&report, |link| link["commit"] == json!(old_rev));
    assert_eq!(
        found.len(),
        1,
        "the previous reference is preserved, never deleted: {report}"
    );
    assert_eq!(found[0]["pending"], json!(true), "{found:?}");
    assert!(
        found[0]["diagnostics"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item
                .as_str()
                .is_some_and(|text| text.contains("no captured rewrite explains it")))),
        "divergence is flagged on the preserved link: {found:?}"
    );
    let invented: Vec<Value> = links_with(&report, |link| link["commit"] == json!(new_rev));
    assert!(
        invented.is_empty(),
        "the unhooked commit is not registered as a rewrite of the old one: {report}"
    );

    // Evidence makes no claim it cannot support: with no captured
    // pair the recorded support stays exactly as recorded, while
    // the divergence above is reconciliation's signal.
    let report = evidence_list(&repo);
    let support = support_by_producer(&report["criteria"][0], "producer-nohook");
    assert_eq!(support["record"]["codeRevision"], json!(old_rev));
    assert_eq!(support["derivedState"], json!("verified"));
    assert!(support.get("rewriteStatus").is_none(), "{support}");
    assert!(support.get("supersededBy").is_none(), "{support}");
    assert!(
        report.get("rewrites").is_none(),
        "no pairs are reported: {report}"
    );
}
