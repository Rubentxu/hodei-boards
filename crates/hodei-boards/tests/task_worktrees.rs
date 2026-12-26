//! Task worktrees across repositories (HDB-86 / DIST-WT1): preparing
//! two repositories for one task binds task, session and repos;
//! identity verifies from each prepared folder without taking
//! another agent's session; a failure on the second tree resumes
//! without duplicating the first or losing the reservation; and
//! cleanup previews first, preserving dirty, moved, foreign and
//! active-other-session trees (never deleting foreign files and
//! never releasing a session on timeout alone).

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
        "hodei-boards-task-worktrees-{tag}-{nanos}-{unique}"
    ));
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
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
        .expect("run binary")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf8 stderr")
}

fn json_of(output: &Output) -> Value {
    let text = stdout(output);
    serde_json::from_str(&text).unwrap_or_else(|error| {
        panic!(
            "stdout is not JSON ({error}): {text}\nstderr: {}",
            stderr(output)
        )
    })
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

fn git_output(cwd: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Creates a committed Git repository whose `main` worktree is `root`.
fn make_primary_repo(root: &Path) {
    fs::create_dir_all(root.join("backlog/tasks")).expect("tasks dir");
    fs::create_dir_all(root.join("backlog/drafts")).expect("drafts dir");
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"Worktree Project\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nfilesystem_only: false\nauto_commit: false\nremote_operations: false\ncheck_active_branches: false\n",
    )
    .expect("config");
    fs::write(
        root.join("backlog/tasks/task-1 - Title TASK-1.md"),
        "---\nid: TASK-1\ntitle: Title TASK-1\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n",
    )
    .expect("task file");
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.email", "t@example.invalid"]);
    git(root, &["config", "user.name", "Tester"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "--no-verify", "-m", "chore: seed"]);
}

/// Creates a committed plain Git repository (no Backlog project).
fn make_plain_repo(root: &Path) {
    fs::create_dir_all(root).expect("repo dir");
    fs::write(root.join("README.md"), "# Second repo\n").expect("readme");
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.email", "t@example.invalid"]);
    git(root, &["config", "user.name", "Tester"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "--no-verify", "-m", "chore: seed"]);
}

fn entry_for<'a>(report: &'a Value, source_name: &str) -> &'a Value {
    report["entries"]
        .as_array()
        .expect("entries array")
        .iter()
        .find(|entry| {
            entry["source"]
                .as_str()
                .is_some_and(|source| source.ends_with(source_name))
        })
        .unwrap_or_else(|| panic!("no entry for {source_name} in {report}"))
}

fn worktree_of(entry: &Value) -> PathBuf {
    PathBuf::from(entry["worktree"].as_str().expect("worktree path"))
}

/// Runs a two-repository start for alice/s1 and returns (report, destA, destB).
fn start_two_repos(primary: &Path, second: &Path, trees: &Path) -> (Value, PathBuf, PathBuf) {
    let output = run(
        primary,
        &[
            "worktree",
            "start",
            "TASK-1",
            "--session",
            "s1",
            "--actor",
            "alice",
            "--repo",
            primary.to_str().expect("utf8"),
            "--repo",
            second.to_str().expect("utf8"),
            "--worktrees-dir",
            trees.to_str().expect("utf8"),
            "--json",
        ],
    );
    assert!(
        output.status.success(),
        "start failed: {}\n{}",
        stdout(&output),
        stderr(&output)
    );
    let report = json_of(&output);
    let dest_a = worktree_of(entry_for(&report, "repo-a"));
    let dest_b = worktree_of(entry_for(&report, "repo-b"));
    (report, dest_a, dest_b)
}

fn inspect(cwd: &Path, task: &str, session: &str) -> Output {
    run(
        cwd,
        &["worktree", "inspect", task, "--session", session, "--json"],
    )
}

#[test]
fn start_prepares_two_repos_and_inspect_verifies_each_folder_without_taking_other_session() {
    let root = scratch("two-repos");
    let primary = root.join("repo-a");
    let second = root.join("repo-b");
    let trees = root.join("trees");
    make_primary_repo(&primary);
    make_plain_repo(&second);

    // The literal task surface: `start --worktree` binds task+session+repos.
    let started = run(
        &primary,
        &[
            "start",
            "--worktree",
            "TASK-1",
            "--session",
            "s1",
            "--actor",
            "alice",
            "--repo",
            primary.to_str().expect("utf8"),
            "--repo",
            second.to_str().expect("utf8"),
            "--worktrees-dir",
            trees.to_str().expect("utf8"),
            "--json",
        ],
    );
    assert!(
        started.status.success(),
        "start --worktree failed: {}\n{}",
        stdout(&started),
        stderr(&started)
    );
    let report = json_of(&started);
    assert_eq!(report["complete"], true, "{report}");
    assert_eq!(report["claimGeneration"], 1, "{report}");
    let dest_a = worktree_of(entry_for(&report, "repo-a"));
    let dest_b = worktree_of(entry_for(&report, "repo-b"));
    for entry in report["entries"].as_array().expect("entries") {
        assert_eq!(entry["status"], "ready", "{entry}");
        assert_eq!(entry["identityOk"], true, "{entry}");
        assert_eq!(entry["branch"], "hodei/task-1", "{entry}");
    }
    assert!(dest_a
        .join("backlog/tasks/task-1 - Title TASK-1.md")
        .is_file());
    assert!(dest_b.join("README.md").is_file());

    // Identity verifies from each prepared folder; the second repo
    // has no Backlog project, so discovery uses its own clone anchor.
    // The numeric shorthand resolves the same binding.
    let shorthand = inspect(&dest_b, "1", "s1");
    assert!(shorthand.status.success(), "{}", stderr(&shorthand));

    for folder in [&dest_a, &dest_b] {
        let inspected = inspect(folder, "TASK-1", "s1");
        assert!(
            inspected.status.success(),
            "inspect from {} failed: {}",
            folder.display(),
            stderr(&inspected)
        );
        let seen = json_of(&inspected);
        assert_eq!(seen["claim"]["holder"], "alice", "{seen}");
        assert_eq!(seen["claim"]["generation"], 1, "{seen}");
        assert_eq!(seen["claim"]["matchesManifest"], true, "{seen}");
        for entry in seen["entries"].as_array().expect("entries") {
            assert_eq!(entry["identityOk"], true, "{seen}");
            assert_eq!(entry["classification"], "ready", "{seen}");
            assert_eq!(entry["registered"], true, "{seen}");
        }
    }

    // Another agent cannot take the reservation or the session.
    let bob = run(
        &primary,
        &[
            "worktree",
            "start",
            "TASK-1",
            "--session",
            "s2",
            "--actor",
            "bob",
            "--repo",
            primary.to_str().expect("utf8"),
            "--repo",
            second.to_str().expect("utf8"),
            "--worktrees-dir",
            trees.to_str().expect("utf8"),
            "--json",
        ],
    );
    assert!(
        !bob.status.success(),
        "bob must be refused: {}",
        stdout(&bob)
    );
    assert!(dest_a.is_dir() && dest_b.is_dir(), "alice trees stay");

    // Alice's binding and reservation are unchanged afterwards.
    let after = inspect(&dest_a, "TASK-1", "s1");
    assert!(after.status.success(), "{}", stderr(&after));
    let seen = json_of(&after);
    assert_eq!(seen["claim"]["holder"], "alice", "{seen}");
    assert_eq!(seen["claim"]["generation"], 1, "{seen}");
    let bob_binding = inspect(&primary, "TASK-1", "s2");
    assert!(!bob_binding.status.success(), "no s2 binding may exist");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn failed_second_tree_resumes_without_duplicating_first_or_losing_reservation() {
    let root = scratch("resume");
    let primary = root.join("repo-a");
    let second = root.join("repo-b");
    let trees = root.join("trees");
    make_primary_repo(&primary);
    make_plain_repo(&second);

    // Occupy the task branch with a manual worktree of the second
    // repository, so creating the second tree must fail.
    let manual = root.join("manual-b");
    git(
        &second,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "hodei/task-1",
            manual.to_str().expect("utf8"),
        ],
    );

    let start_args: Vec<String> = [
        "worktree",
        "start",
        "TASK-1",
        "--session",
        "s1",
        "--actor",
        "alice",
        "--repo",
        primary.to_str().expect("utf8"),
        "--repo",
        second.to_str().expect("utf8"),
        "--worktrees-dir",
        trees.to_str().expect("utf8"),
        "--json",
    ]
    .iter()
    .map(|arg| arg.to_string())
    .collect();
    let start_refs: Vec<&str> = start_args.iter().map(String::as_str).collect();

    let first = run(&primary, &start_refs);
    assert!(!first.status.success(), "first start must stop partway");
    let partial = json_of(&first);
    assert_eq!(partial["complete"], false, "{partial}");
    let generation = partial["claimGeneration"].as_u64().expect("generation");
    let dest_a = worktree_of(entry_for(&partial, "repo-a"));
    assert_eq!(
        entry_for(&partial, "repo-a")["status"],
        "ready",
        "{partial}"
    );
    assert_eq!(
        entry_for(&partial, "repo-b")["status"],
        "failed",
        "{partial}"
    );
    assert!(dest_a.is_dir(), "the first tree stays ready");

    // Free the branch and resume the very same start.
    git(
        &second,
        &["worktree", "remove", manual.to_str().expect("utf8")],
    );
    let resumed = run(&primary, &start_refs);
    assert!(
        resumed.status.success(),
        "resume failed: {}\n{}",
        stdout(&resumed),
        stderr(&resumed)
    );
    let done = json_of(&resumed);
    assert_eq!(done["complete"], true, "{done}");
    assert_eq!(done["resumed"], true, "{done}");
    assert_eq!(
        done["claimGeneration"].as_u64().expect("generation"),
        generation,
        "the reservation is not lost or re-minted: {done}"
    );
    assert_eq!(
        entry_for(&done, "repo-a")["reused"],
        true,
        "the first tree is reused, not duplicated: {done}"
    );

    // Exactly one registration of the first tree in its repository.
    let listing = git_output(&primary, &["worktree", "list", "--porcelain"]);
    let registrations = listing
        .lines()
        .filter(|line| *line == format!("worktree {}", dest_a.display()))
        .count();
    assert_eq!(registrations, 1, "listing:\n{listing}");
    let branch_registrations = listing
        .lines()
        .filter(|line| *line == "branch refs/heads/hodei/task-1")
        .count();
    assert_eq!(branch_registrations, 1, "listing:\n{listing}");

    let inspected = inspect(&primary, "TASK-1", "s1");
    assert!(inspected.status.success(), "{}", stderr(&inspected));
    assert_eq!(json_of(&inspected)["claim"]["generation"], generation);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cleanup_previews_first_and_preserves_dirty_tree_until_it_is_clean() {
    let root = scratch("dirty");
    let primary = root.join("repo-a");
    let second = root.join("repo-b");
    let trees = root.join("trees");
    make_primary_repo(&primary);
    make_plain_repo(&second);
    let (_report, dest_a, dest_b) = start_two_repos(&primary, &second, &trees);

    fs::write(dest_b.join("scratch.txt"), "keep me\n").expect("dirty file");
    fs::write(dest_b.join("README.md"), "modified\n").expect("dirty tracked file");

    let cleanup = |extra: &[&str]| {
        let mut args: Vec<&str> = vec![
            "worktree",
            "cleanup",
            "TASK-1",
            "--session",
            "s1",
            "--actor",
            "alice",
            "--json",
        ];
        args.extend(extra);
        run(&primary, &args)
    };

    // Preview: decisions are shown, nothing is removed or released.
    let preview = cleanup(&[]);
    assert!(preview.status.success(), "{}", stderr(&preview));
    let seen = json_of(&preview);
    assert_eq!(seen["confirmed"], false, "{seen}");
    assert_eq!(seen["claimReleased"], false, "{seen}");
    assert_eq!(entry_for(&seen, "repo-a")["decision"], "remove", "{seen}");
    assert_eq!(
        entry_for(&seen, "repo-b")["decision"],
        "preserve-dirty",
        "{seen}"
    );
    assert!(
        dest_a.is_dir() && dest_b.is_dir(),
        "preview removes nothing"
    );

    // Confirmed: the clean tree goes, the dirty tree and its files stay,
    // and the reservation stands because a tree was preserved.
    let confirmed = cleanup(&["--yes"]);
    assert!(!confirmed.status.success(), "preserved tree exits 1");
    let seen = json_of(&confirmed);
    assert_eq!(seen["confirmed"], true, "{seen}");
    assert_eq!(seen["claimReleased"], false, "{seen}");
    assert!(!dest_a.exists(), "clean tree removed");
    assert_eq!(
        fs::read_to_string(dest_b.join("scratch.txt")).expect("dirty file survives"),
        "keep me\n"
    );
    let inspected = inspect(&primary, "TASK-1", "s1");
    assert!(inspected.status.success(), "{}", stderr(&inspected));
    let seen = json_of(&inspected);
    assert_eq!(
        seen["entries"].as_array().expect("entries").len(),
        1,
        "{seen}"
    );
    assert_eq!(seen["claim"]["holder"], "alice", "{seen}");
    assert_eq!(seen["claim"]["matchesManifest"], true, "{seen}");

    // Cleaning the tree lets a second confirmed cleanup finish and
    // only then release the reservation.
    fs::remove_file(dest_b.join("scratch.txt")).expect("remove scratch");
    git(&dest_b, &["checkout", "--", "README.md"]);
    let finished = cleanup(&["--yes"]);
    assert!(
        finished.status.success(),
        "{}\n{}",
        stdout(&finished),
        stderr(&finished)
    );
    let seen = json_of(&finished);
    assert_eq!(seen["complete"], true, "{seen}");
    assert_eq!(seen["claimReleased"], true, "{seen}");
    assert!(!dest_b.exists());
    let gone = inspect(&primary, "TASK-1", "s1");
    assert!(
        !gone.status.success(),
        "the binding is gone after completion"
    );
    let listing = git_output(&primary, &["worktree", "list", "--porcelain"]);
    assert_eq!(
        listing
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count(),
        1,
        "only the main worktree remains:\n{listing}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cleanup_preserves_moved_tree_and_refuses_to_take_another_agents_session() {
    let root = scratch("moved");
    let primary = root.join("repo-a");
    let second = root.join("repo-b");
    let trees = root.join("trees");
    make_primary_repo(&primary);
    make_plain_repo(&second);
    let (_report, dest_a, dest_b) = start_two_repos(&primary, &second, &trees);

    // Another actor cannot clean up (or release) this session.
    let bob = run(
        &primary,
        &[
            "worktree",
            "cleanup",
            "TASK-1",
            "--session",
            "s1",
            "--actor",
            "bob",
            "--yes",
            "--json",
        ],
    );
    assert!(!bob.status.success(), "bob cleanup must be refused");
    assert!(dest_a.is_dir() && dest_b.is_dir(), "both trees stay");
    let inspected = inspect(&primary, "TASK-1", "s1");
    assert_eq!(json_of(&inspected)["claim"]["holder"], "alice");

    // Move the second tree aside with a marker file inside.
    let moved_b = root.join("moved-b");
    fs::write(dest_b.join("marker.txt"), "moved with me\n").expect("marker");
    fs::rename(&dest_b, &moved_b).expect("move tree");

    let preview = run(
        &primary,
        &[
            "worktree",
            "cleanup",
            "TASK-1",
            "--session",
            "s1",
            "--actor",
            "alice",
            "--json",
        ],
    );
    assert!(preview.status.success(), "{}", stderr(&preview));
    let seen = json_of(&preview);
    assert_eq!(
        entry_for(&seen, "repo-b")["decision"],
        "preserve-moved-or-missing",
        "{seen}"
    );
    assert!(dest_a.is_dir(), "preview removes nothing");

    let confirmed = run(
        &primary,
        &[
            "worktree",
            "cleanup",
            "TASK-1",
            "--session",
            "s1",
            "--actor",
            "alice",
            "--yes",
            "--json",
        ],
    );
    assert!(!confirmed.status.success(), "a preserved tree exits 1");
    let seen = json_of(&confirmed);
    assert_eq!(seen["claimReleased"], false, "{seen}");
    assert!(!dest_a.exists(), "the clean tree is removed");
    assert_eq!(
        fs::read_to_string(moved_b.join("marker.txt")).expect("moved tree survives"),
        "moved with me\n"
    );
    assert!(!dest_b.exists(), "the reserved path is not recreated");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn start_refuses_foreign_destination_and_preserves_its_files() {
    let root = scratch("foreign");
    let primary = root.join("repo-a");
    let second = root.join("repo-b");
    let trees = root.join("trees");
    make_primary_repo(&primary);
    make_plain_repo(&second);

    // The deterministic destination of the second repo already holds
    // somebody else's files. Its segment carries the short hash of
    // the clone-common directory, exactly as the start computes it.
    let common = fs::canonicalize(second.join(".git")).expect("common dir");
    let fingerprint =
        &hodei_boards_backlog::locks::sha256_hex(common.to_string_lossy().as_bytes())[..8];
    let foreign = trees.join("task-1").join(format!("repo-b-{fingerprint}"));
    fs::create_dir_all(&foreign).expect("foreign dir");
    fs::write(foreign.join("foreign.txt"), "not yours\n").expect("foreign file");

    let output = run(
        &primary,
        &[
            "worktree",
            "start",
            "TASK-1",
            "--session",
            "s1",
            "--actor",
            "alice",
            "--repo",
            primary.to_str().expect("utf8"),
            "--repo",
            second.to_str().expect("utf8"),
            "--worktrees-dir",
            trees.to_str().expect("utf8"),
            "--json",
        ],
    );
    assert!(
        !output.status.success(),
        "foreign destination stops the start"
    );
    let seen = json_of(&output);
    assert_eq!(entry_for(&seen, "repo-b")["status"], "failed", "{seen}");
    assert_eq!(
        fs::read_to_string(foreign.join("foreign.txt")).expect("foreign file survives"),
        "not yours\n"
    );

    // Removing the foreign dir by hand lets the same start resume.
    fs::remove_dir_all(&foreign).expect("remove foreign dir");
    let (_report, _dest_a, dest_b) = start_two_repos(&primary, &second, &trees);
    assert!(dest_b.join("README.md").is_file());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn expired_lease_alone_never_releases_or_removes_anything() {
    use hodei_boards_backlog::project::ProjectContext;
    use hodei_boards_backlog::workspace::{
        cleanup_task_worktree_manifest, inspect_task_worktree_manifest,
        load_task_worktree_manifest, start_task_worktrees, task_worktree_manifest_path,
        TaskWorktreeCleanupRequest, TaskWorktreeError, TaskWorktreeRepoRequest,
        TaskWorktreeStartRequest,
    };

    let root = scratch("expired");
    let primary = root.join("repo-a");
    let second = root.join("repo-b");
    let trees = root.join("trees");
    make_primary_repo(&primary);
    make_plain_repo(&second);

    let project = ProjectContext::open(&primary).expect("open primary");
    let started = start_task_worktrees(
        &project,
        &TaskWorktreeStartRequest {
            task_id: "TASK-1".to_string(),
            session_id: "s1".to_string(),
            actor: "alice".to_string(),
            repos: vec![
                TaskWorktreeRepoRequest {
                    source: primary.clone(),
                    branch: None,
                },
                TaskWorktreeRepoRequest {
                    source: second.clone(),
                    branch: None,
                },
            ],
            worktrees_dir: Some(trees.clone()),
            branch: None,
            ttl_secs: 10,
            now_unix: 1_000,
        },
    )
    .expect("start at t=1000 with a 10s lease");
    let dest_a = started.entries[0].worktree.clone();
    let dest_b = started.entries[1].worktree.clone();
    let common = started.entries[0].source_common_dir.clone();
    let manifest =
        load_task_worktree_manifest(&task_worktree_manifest_path(&common, "TASK-1", "s1"))
            .expect("manifest");

    // Long after expiry the lease reads expired-unconfirmed: expiry
    // alone never confirms that the session stopped.
    let later = 2_000;
    let inspected =
        inspect_task_worktree_manifest(&project, &manifest, later).expect("inspect later");
    assert!(inspected.claim.expired_unconfirmed, "{inspected:?}");
    assert!(inspected.claim.matches_manifest, "{inspected:?}");
    assert!(!inspected.claim.active, "{inspected:?}");

    // A preview at that clock removes nothing and releases nothing.
    let preview = cleanup_task_worktree_manifest(
        &project,
        &manifest,
        &TaskWorktreeCleanupRequest {
            task_id: "TASK-1".to_string(),
            session_id: "s1".to_string(),
            actor: "alice".to_string(),
            confirm: false,
            now_unix: later,
        },
    )
    .expect("preview cleanup");
    assert!(!preview.claim_released);
    assert!(dest_a.is_dir() && dest_b.is_dir());
    let store = hodei_boards_backlog::claims::FileClaimStore::for_project(&project);
    let held = store
        .current("TASK-1")
        .expect("claim read")
        .expect("claim stands");
    assert_eq!(held.status, "active");
    assert_eq!(held.generation, manifest.claim_generation);

    // Another actor cannot use the expiry to take the session.
    let theft = cleanup_task_worktree_manifest(
        &project,
        &manifest,
        &TaskWorktreeCleanupRequest {
            task_id: "TASK-1".to_string(),
            session_id: "s1".to_string(),
            actor: "bob".to_string(),
            confirm: true,
            now_unix: later,
        },
    );
    assert!(
        matches!(theft, Err(TaskWorktreeError::SessionMismatch(_))),
        "{theft:?}"
    );
    assert!(dest_a.is_dir() && dest_b.is_dir());

    // The owner's own explicitly confirmed cleanup still finishes the
    // job: that release comes from her confirmation, not the timeout.
    let finished = cleanup_task_worktree_manifest(
        &project,
        &manifest,
        &TaskWorktreeCleanupRequest {
            task_id: "TASK-1".to_string(),
            session_id: "s1".to_string(),
            actor: "alice".to_string(),
            confirm: true,
            now_unix: later,
        },
    )
    .expect("owner confirmed cleanup");
    assert!(finished.is_complete(), "{finished:?}");
    assert!(finished.claim_released, "{finished:?}");
    assert!(!dest_a.exists() && !dest_b.exists());

    let _ = fs::remove_dir_all(&root);
}

/// Regression (independent review of 5e1069d): an expired lease must
/// not let another actor take the session through `start` with a
/// different worktrees directory. The pre-claim guard now refuses
/// whenever the live reservation still matches another session's
/// manifest, regardless of destination, so no succession generation
/// is minted and the owner's manifest, claim and cleanup survive.
/// The owner herself may still resume after expiry (generation 1
/// to 2 through her own session).
#[test]
fn expired_lease_cannot_be_taken_by_start_in_another_worktrees_dir() {
    use hodei_boards_backlog::project::ProjectContext;
    use hodei_boards_backlog::workspace::{
        cleanup_task_worktree_manifest, load_task_worktree_manifest, start_task_worktrees,
        task_worktree_manifest_path, TaskWorktreeCleanupRequest, TaskWorktreeError,
        TaskWorktreeRepoRequest, TaskWorktreeStartRequest,
    };

    let root = scratch("expired-other-dir");
    let primary = root.join("repo-a");
    let second = root.join("repo-b");
    let trees = root.join("trees");
    let other_trees = root.join("other-trees");
    make_primary_repo(&primary);
    make_plain_repo(&second);

    let project = ProjectContext::open(&primary).expect("open primary");
    let repo_requests = || {
        vec![
            TaskWorktreeRepoRequest {
                source: primary.clone(),
                branch: None,
            },
            TaskWorktreeRepoRequest {
                source: second.clone(),
                branch: None,
            },
        ]
    };
    let store = hodei_boards_backlog::claims::FileClaimStore::for_project(&project);
    let claim_snapshot = |what: &str| {
        let held = store
            .current("TASK-1")
            .expect("claim read")
            .unwrap_or_else(|| panic!("claim must stand after {what}"));
        (
            held.holder_subject.clone(),
            held.generation,
            held.status.clone(),
        )
    };

    let started = start_task_worktrees(
        &project,
        &TaskWorktreeStartRequest {
            task_id: "TASK-1".to_string(),
            session_id: "s1".to_string(),
            actor: "alice".to_string(),
            repos: repo_requests(),
            worktrees_dir: Some(trees.clone()),
            branch: None,
            ttl_secs: 10,
            now_unix: 1_000,
        },
    )
    .expect("alice start at t=1000");
    assert_eq!(started.claim_generation, 1);
    let dest_a = started.entries[0].worktree.clone();
    let dest_b = started.entries[1].worktree.clone();
    let common = started.entries[0].source_common_dir.clone();
    let alice_manifest_path = task_worktree_manifest_path(&common, "TASK-1", "s1");
    let manifest_bytes_before = fs::read(&alice_manifest_path).expect("alice manifest bytes");

    // Bob, at t=2000 with alice's lease expired, through start in a
    // DIFFERENT worktrees directory: refused before minting.
    let bob = start_task_worktrees(
        &project,
        &TaskWorktreeStartRequest {
            task_id: "TASK-1".to_string(),
            session_id: "s2".to_string(),
            actor: "bob".to_string(),
            repos: repo_requests(),
            worktrees_dir: Some(other_trees.clone()),
            branch: None,
            ttl_secs: 10,
            now_unix: 2_000,
        },
    );
    assert!(
        matches!(bob, Err(TaskWorktreeError::SessionMismatch(_))),
        "bob start must be refused pre-claim: {bob:?}"
    );
    assert_eq!(
        claim_snapshot("bob start"),
        (Some("alice".to_string()), 1, "active".to_string()),
        "no succession generation was minted"
    );
    assert_eq!(
        fs::read(&alice_manifest_path).expect("alice manifest bytes after"),
        manifest_bytes_before,
        "alice manifest is byte-identical"
    );
    assert!(
        !task_worktree_manifest_path(&common, "TASK-1", "s2").exists(),
        "no bob manifest was persisted"
    );
    assert!(!other_trees.exists(), "bob created no trees");
    assert!(dest_a.is_dir() && dest_b.is_dir(), "alice trees stay");

    // The owner herself may resume after expiry: same session,
    // succession 1 -> 2, trees reused.
    let resumed = start_task_worktrees(
        &project,
        &TaskWorktreeStartRequest {
            task_id: "TASK-1".to_string(),
            session_id: "s1".to_string(),
            actor: "alice".to_string(),
            repos: repo_requests(),
            worktrees_dir: Some(trees.clone()),
            branch: None,
            ttl_secs: 10,
            now_unix: 2_000,
        },
    )
    .expect("alice resumes her own session after expiry");
    assert_eq!(resumed.claim_generation, 2, "{resumed:?}");
    assert!(resumed.resumed, "{resumed:?}");

    // A second bob attempt after the new expiry is refused too.
    let bob_again = start_task_worktrees(
        &project,
        &TaskWorktreeStartRequest {
            task_id: "TASK-1".to_string(),
            session_id: "s2".to_string(),
            actor: "bob".to_string(),
            repos: repo_requests(),
            worktrees_dir: Some(other_trees.clone()),
            branch: None,
            ttl_secs: 10,
            now_unix: 3_000,
        },
    );
    assert!(
        matches!(bob_again, Err(TaskWorktreeError::SessionMismatch(_))),
        "{bob_again:?}"
    );
    assert_eq!(
        claim_snapshot("second bob start"),
        (Some("alice".to_string()), 2, "active".to_string())
    );

    // Alice's cleanup still works end to end.
    let manifest = load_task_worktree_manifest(&alice_manifest_path).expect("alice manifest");
    assert_eq!(manifest.claim_generation, 2);
    let finished = cleanup_task_worktree_manifest(
        &project,
        &manifest,
        &TaskWorktreeCleanupRequest {
            task_id: "TASK-1".to_string(),
            session_id: "s1".to_string(),
            actor: "alice".to_string(),
            confirm: true,
            now_unix: 3_000,
        },
    )
    .expect("alice cleanup after bob attempts");
    assert!(finished.is_complete(), "{finished:?}");
    assert!(finished.claim_released, "{finished:?}");
    assert!(!dest_a.exists() && !dest_b.exists());

    let _ = fs::remove_dir_all(&root);
}
