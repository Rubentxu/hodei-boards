//! HDB-110 [Boards][REV1-QA2] short independent protection of the
//! shared reservation: the effective claim provider selection
//! delivered by CLA1 (HDB-72), CLA2 (HDB-78) and demonstrated at
//! load scale by QA1 (HDB-98), here covered by one short journey
//! with no agent harness and no fifty-client matrix.
//!
//! Acceptance mapping (all through the real binary in real Git
//! checkouts, sequentially, so the run stays in normal suite
//! time; section timings are printed as `HDB110_METRIC` lines on
//! `--nocapture` runs):
//!
//! - AC1: two linked worktrees of the same clone and source get
//!   exactly one winner for `TASK-1`; the same task ID in an
//!   independent clone (a different source) reserves
//!   independently at generation 1 with no collision.
//! - AC2: a `filesystem_only` project and a non-Git checkout
//!   (no common directory to share through) both declare
//!   `claimScopeVisibility: local` in claim and explain output
//!   (JSON and plain) and reserve only locally; two clones
//!   connected through one common Git directory
//!   (`commondir` link, the Git mechanism linked worktrees
//!   use) contend for a single shared winner and declare
//!   `shared-clone`.
//! - AC3: after release and succession to generation 2 in a
//!   sibling worktree, the generation-1 token is rejected as
//!   stale for renew and release from either worktree.
//!
//! Real agent sessions are `NOT_RUN` by design here: this
//! journey drives the binary as a process client only, which
//! is the short independent protection QA1's matrix does not
//! replace. All temporaries live under one guarded directory
//! removed on drop, including on panic.
//!
//! Tiering (HDB-109): this file is the fast tier — identity,
//! reservation and provider-visibility journeys that run in
//! the default `cargo test` suite. The full 20-worktree /
//! 50-client scenario with repeated fault passes is the
//! scheduled tier in `convergence_dist_qa1.rs` (`#[ignore]`d;
//! run with `-- --ignored`), and two real agent sessions
//! reserving, recording evidence and recovering work are the
//! opt-in tier in `convergence_real_agents.rs` (`#[ignore]`d;
//! `NOT_RUN` legible without a harness, contrasted receipts
//! with one). Nothing here claims either opt-in tier.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Temporary scenario directory, removed on drop even on panic.
struct TempGuard {
    path: PathBuf,
}

impl TempGuard {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |delta| delta.as_nanos());
        let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "hodei-boards-hdb110-{tag}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("scenario dir");
        Self { path }
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    for var in [
        "BACKLOG_CWD",
        "HODEI_BOARDS_ASSOCIATION_FILE",
        "HODEI_BOARDS_WORKSPACE_FILE",
        "HODEI_BOARDS_CACHE_DIR",
        "HODEI_BOARDS_NO_CACHE",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
    ] {
        command.env_remove(var);
    }
    command
}

fn run(cwd: &Path, args: &[&str]) -> Output {
    binary()
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run hodei-boards binary")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn combined(output: &Output) -> String {
    format!("{}{}", stdout(output), stderr(output))
}

fn parse_json(output: &Output) -> Value {
    let text = stdout(output);
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {text}\n{}", stderr(output)))
}

fn git_command(cwd: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args);
    command
}

fn git(cwd: &Path, args: &[&str]) {
    let output = git_command(cwd, args).output().expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_output(cwd: &Path, args: &[&str]) -> Option<String> {
    let output = git_command(cwd, args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Writes one project carrying task `TASK-1`; no Git repository is
/// created here (callers decide the checkout posture).
fn make_project(root: &Path, filesystem_only: bool) {
    fs::create_dir_all(root.join("backlog/tasks")).expect("tasks dir");
    fs::create_dir_all(root.join("backlog/drafts")).expect("drafts dir");
    fs::write(
        root.join("backlog/config.yml"),
        format!(
            "\"project_name\": \"QA2 Claims\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nfilesystem_only: {filesystem_only}\nauto_commit: false\nremote_operations: false\ncheck_active_branches: false\n"
        ),
    )
    .expect("config");
    fs::write(
        root.join("backlog/tasks/task-1 - Title TASK-1.md"),
        "---\nid: TASK-1\ntitle: Title TASK-1\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n",
    )
    .expect("task file");
}

fn init_repo(root: &Path) {
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.email", "t@example.invalid"]);
    git(root, &["config", "user.name", "Tester"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "--no-verify", "-m", "chore: seed"]);
}

fn add_worktree(repo: &Path, branch: &str, path: &Path) {
    let _ = fs::remove_dir_all(path);
    git(
        repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            branch,
            path.to_str().expect("utf8 path"),
        ],
    );
}

fn claim_json(cwd: &Path, actor: &str) -> Output {
    run(
        cwd,
        &[
            "task", "claim", "TASK-1", "--actor", actor, "--ttl", "3600", "--json",
        ],
    )
}

fn claim_plain(cwd: &Path, actor: &str) -> Output {
    run(
        cwd,
        &["task", "claim", "TASK-1", "--actor", actor, "--ttl", "3600"],
    )
}

fn explain_json(cwd: &Path, actor: &str) -> Output {
    run(
        cwd,
        &["task", "explain", "TASK-1", "--actor", actor, "--json"],
    )
}

fn explain_plain(cwd: &Path, actor: &str) -> Output {
    run(cwd, &["task", "explain", "TASK-1", "--actor", actor])
}

fn renew(cwd: &Path, actor: &str, generation: u64) -> Output {
    run(
        cwd,
        &[
            "task",
            "renew",
            "TASK-1",
            "--actor",
            actor,
            "--generation",
            &generation.to_string(),
            "--ttl",
            "3600",
            "--json",
        ],
    )
}

fn release(cwd: &Path, actor: &str, generation: u64) -> Output {
    run(
        cwd,
        &[
            "task",
            "release",
            "TASK-1",
            "--actor",
            actor,
            "--generation",
            &generation.to_string(),
            "--json",
        ],
    )
}

fn lap(started: Instant, section: &str) {
    eprintln!(
        "HDB110_METRIC section={section} elapsed_ms={}",
        started.elapsed().as_millis()
    );
}

/// AC1 (one winner), AC3 (stale generation after succession):
/// sibling worktrees of one clone and source share one
/// reservation; after release and succession in the sibling,
/// the old generation is rejected from either worktree.
#[test]
fn sibling_worktrees_one_winner_and_stale_generation_rejected() {
    let started = Instant::now();
    let guard = TempGuard::new("siblings");
    let repo = guard.path.join("repo");
    make_project(&repo, false);
    init_repo(&repo);
    let wt_a = guard.path.join("wt-a");
    let wt_b = guard.path.join("wt-b");
    add_worktree(&repo, "qa2-a", &wt_a);
    add_worktree(&repo, "qa2-b", &wt_b);

    let claimed = claim_plain(&wt_a, "alice");
    assert!(claimed.status.success(), "{}", combined(&claimed));
    let text = stdout(&claimed);
    assert!(text.contains("generation 1"), "{text}");
    assert!(text.contains("claim-scope shared-clone"), "{text}");

    let rival = claim_json(&wt_b, "bob");
    assert!(!rival.status.success(), "{}", combined(&rival));
    assert!(
        combined(&rival).contains("held by another actor"),
        "{}",
        combined(&rival)
    );
    let explained = explain_json(&wt_b, "bob");
    assert!(explained.status.success(), "{}", combined(&explained));
    let report = parse_json(&explained);
    assert_eq!(report["claimState"], json!("held-by-other"), "{report}");
    assert_eq!(report["claimHolderSubject"], json!("alice"), "{report}");
    assert_eq!(report["claimGeneration"], json!(1), "{report}");
    assert_eq!(
        report["claimScopeVisibility"],
        json!("shared-clone"),
        "{report}"
    );
    assert_eq!(report["eligible"], json!(false), "{report}");
    lap(started, "ac1_sibling_one_winner");

    // Succession: release generation 1 at home, claim generation
    // 2 from the sibling. Generation 1 is fenced everywhere.
    let released = release(&wt_a, "alice", 1);
    assert!(released.status.success(), "{}", combined(&released));
    let successor = claim_json(&wt_b, "bob");
    assert!(successor.status.success(), "{}", combined(&successor));
    let record = parse_json(&successor);
    assert_eq!(record["generation"], json!(2), "{record}");
    assert_eq!(
        record["claimScopeVisibility"],
        json!("shared-clone"),
        "{record}"
    );

    let stale_renew = renew(&wt_a, "alice", 1);
    assert!(!stale_renew.status.success(), "{}", combined(&stale_renew));
    assert!(
        combined(&stale_renew).contains("stale claim generation"),
        "{}",
        combined(&stale_renew)
    );
    let stale_release = release(&wt_b, "alice", 1);
    assert!(
        !stale_release.status.success(),
        "{}",
        combined(&stale_release)
    );
    assert!(
        combined(&stale_release).contains("stale claim generation"),
        "{}",
        combined(&stale_release)
    );
    let explained = explain_json(&wt_a, "alice");
    let report = parse_json(&explained);
    assert_eq!(report["claimHolderSubject"], json!("bob"), "{report}");
    assert_eq!(report["claimGeneration"], json!(2), "{report}");
    lap(started, "ac3_stale_generation_after_succession");
}

/// AC1 (no cross-source collision): the same task ID in an
/// independent clone is a different source and reserves at its
/// own generation 1, leaving the first source untouched.
#[test]
fn same_task_id_in_independent_clone_does_not_collide() {
    let started = Instant::now();
    let guard = TempGuard::new("sources");
    let repo = guard.path.join("repo");
    make_project(&repo, false);
    init_repo(&repo);
    let clone2 = guard.path.join("clone2");
    git(
        &guard.path,
        &[
            "clone",
            "-q",
            repo.to_str().expect("utf8"),
            clone2.to_str().expect("utf8"),
        ],
    );

    let first = claim_json(&repo, "alice");
    assert!(first.status.success(), "{}", combined(&first));
    let record = parse_json(&first);
    assert_eq!(record["generation"], json!(1), "{record}");
    assert_eq!(
        record["claimScopeVisibility"],
        json!("shared-clone"),
        "{record}"
    );

    let second = claim_json(&clone2, "bob");
    assert!(second.status.success(), "{}", combined(&second));
    let record = parse_json(&second);
    assert_eq!(record["generation"], json!(1), "{record}");
    assert_eq!(
        record["claimScopeVisibility"],
        json!("shared-clone"),
        "{record}"
    );

    // Each source still explains only its own winner.
    let report = parse_json(&explain_json(&clone2, "bob"));
    assert_eq!(report["claimState"], json!("held-by-you"), "{report}");
    assert_eq!(report["claimGeneration"], json!(1), "{report}");
    let report = parse_json(&explain_json(&repo, "alice"));
    assert_eq!(report["claimState"], json!("held-by-you"), "{report}");
    assert_eq!(report["claimHolderSubject"], json!("alice"), "{report}");
    lap(started, "ac1_independent_source_no_collision");
}

/// AC2 (common authority): two clones connected through one
/// common Git directory share a single winner. The connection
/// is Git's own `commondir` link (the mechanism linked
/// worktrees use), verified through `git rev-parse` before
/// anyone contends.
#[test]
fn connected_clones_share_one_common_authority() {
    let started = Instant::now();
    let guard = TempGuard::new("connected");
    let repo = guard.path.join("repo");
    make_project(&repo, false);
    init_repo(&repo);
    let connected = guard.path.join("clone-connected");
    git(
        &guard.path,
        &[
            "clone",
            "-q",
            repo.to_str().expect("utf8"),
            connected.to_str().expect("utf8"),
        ],
    );
    let common_dir = repo.join(".git");
    fs::write(
        connected.join(".git/commondir"),
        format!("{}\n", common_dir.display()),
    )
    .expect("commondir link");
    let resolved = git_output(
        &connected,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .expect("connected clone resolves a common dir");
    assert_eq!(
        fs::canonicalize(Path::new(&resolved)).expect("canonical common"),
        fs::canonicalize(&common_dir).expect("canonical repo .git"),
        "connected clone must resolve to the same common Git directory"
    );

    let first = claim_json(&repo, "alice");
    assert!(first.status.success(), "{}", combined(&first));
    let rival = claim_json(&connected, "bob");
    assert!(!rival.status.success(), "{}", combined(&rival));
    assert!(
        combined(&rival).contains("held by another actor"),
        "{}",
        combined(&rival)
    );
    let report = parse_json(&explain_json(&connected, "bob"));
    assert_eq!(report["claimState"], json!("held-by-other"), "{report}");
    assert_eq!(report["claimHolderSubject"], json!("alice"), "{report}");
    assert_eq!(report["claimGeneration"], json!(1), "{report}");
    assert_eq!(
        report["claimScopeVisibility"],
        json!("shared-clone"),
        "{report}"
    );
    lap(started, "ac2_connected_clones_common_authority");
}

/// AC2 (explicit local scope, filesystem-only profile): the
/// claim and explain outputs declare `local`, and a second
/// filesystem-only source reserves the same ID independently
/// because no shared authority exists to contend through.
#[test]
fn filesystem_only_declares_local_scope() {
    let started = Instant::now();
    let guard = TempGuard::new("fsonly");
    let fs_a = guard.path.join("fs-a");
    make_project(&fs_a, true);

    let claimed = claim_plain(&fs_a, "alice");
    assert!(claimed.status.success(), "{}", combined(&claimed));
    let text = stdout(&claimed);
    assert!(text.contains("claim-scope local"), "{text}");

    let explained = explain_plain(&fs_a, "bob");
    assert!(explained.status.success(), "{}", combined(&explained));
    let text = stdout(&explained);
    assert!(text.contains("Claim scope visibility: local"), "{text}");
    assert!(text.contains("held-by-other"), "{text}");
    let report = parse_json(&explain_json(&fs_a, "bob"));
    assert_eq!(report["claimScopeVisibility"], json!("local"), "{report}");
    assert_eq!(report["claimHolderSubject"], json!("alice"), "{report}");

    let fs_b = guard.path.join("fs-b");
    make_project(&fs_b, true);
    let second = claim_json(&fs_b, "bob");
    assert!(second.status.success(), "{}", combined(&second));
    let record = parse_json(&second);
    assert_eq!(record["generation"], json!(1), "{record}");
    assert_eq!(record["claimScopeVisibility"], json!("local"), "{record}");
    let report = parse_json(&explain_json(&fs_a, "alice"));
    assert_eq!(report["claimState"], json!("held-by-you"), "{report}");
    lap(started, "ac2_filesystem_only_local_scope");
}

/// AC2 (explicit local scope, clone without a common
/// directory): a plain directory that is not inside any Git
/// work tree has no `common_dir` to share through, so its
/// reservation is local and says so in every output.
#[test]
fn clone_without_common_dir_declares_local_scope() {
    let started = Instant::now();
    let guard = TempGuard::new("nogit");
    let plain = guard.path.join("plain");
    make_project(&plain, false);
    assert_eq!(
        git_output(&plain, &["rev-parse", "--show-toplevel"]),
        None,
        "the fixture must stay outside any Git work tree"
    );

    let claimed = claim_json(&plain, "alice");
    assert!(claimed.status.success(), "{}", combined(&claimed));
    let record = parse_json(&claimed);
    assert_eq!(record["generation"], json!(1), "{record}");
    assert_eq!(record["claimScopeVisibility"], json!("local"), "{record}");

    let explained = explain_plain(&plain, "bob");
    assert!(explained.status.success(), "{}", combined(&explained));
    let text = stdout(&explained);
    assert!(text.contains("Claim scope visibility: local"), "{text}");
    let report = parse_json(&explain_json(&plain, "bob"));
    assert_eq!(report["claimScopeVisibility"], json!("local"), "{report}");
    lap(started, "ac2_no_common_dir_local_scope");
}
