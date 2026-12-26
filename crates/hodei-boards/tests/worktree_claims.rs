//! Claim exclusivity across sibling worktrees and sources (HDB-72 /
//! DIST-CLA1): two processes in distinct worktrees of one clone
//! compete for the same task and only one reservation is valid; the
//! same human task ID in two independent sources is reserved
//! independently; succession fences old renewals and releases, and a
//! reservation written before the shared location existed (under the
//! project `backlog/.locks`) stays valid and renewable by its holder.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "hodei-boards-claims-{tag}-{nanos}-{unique}-{}",
        std::process::id()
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
    let mut command = binary();
    command.args(args).current_dir(cwd);
    command.output().expect("run binary")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf8 stderr")
}

fn parse_json(output: &Output) -> Value {
    serde_json::from_str(&stdout(output))
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", stdout(output)))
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

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// Creates a committed Git clone whose `main` worktree is `root`,
/// holding one committed task `TASK-1`.
fn make_repo(root: &Path) {
    fs::create_dir_all(root.join("backlog/tasks")).expect("tasks dir");
    fs::create_dir_all(root.join("backlog/drafts")).expect("drafts dir");
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Claims Worktrees\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nfilesystem_only: false\nauto_commit: false\nremote_operations: false\ncheck_active_branches: false\n",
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

/// Writes a reservation exactly as the pre-shared-location store did
/// (under the checkout's own `backlog/.locks`), for `holder` at
/// `generation` expiring at `lease_expires_at_unix`.
fn seed_legacy_claim(worktree: &Path, holder: &str, generation: u64, lease_expires_at_unix: i64) {
    let locks = worktree.join("backlog/.locks");
    fs::create_dir_all(&locks).expect("legacy locks dir");
    let record = json!({
        "scope": "TASK-1",
        "provider": "compatible-file",
        "status": "active",
        "holder_subject": holder,
        "holder_kind": "local",
        "holder_account": null,
        "generation": generation,
        "lease_expires_at_unix": lease_expires_at_unix,
        "quarantined": false,
        "unresolved_operations": 0,
    });
    fs::write(
        locks.join("claim-task-1.json"),
        serde_json::to_string_pretty(&record).expect("record json"),
    )
    .expect("seed legacy record");
}

fn claim(cwd: &Path, actor: &str) -> Output {
    run(
        cwd,
        &[
            "task", "claim", "TASK-1", "--actor", actor, "--ttl", "3600", "--json",
        ],
    )
}

/// Criterion 1: two simultaneous processes in distinct worktrees of
/// one clone compete for the same task; exactly one reservation is
/// valid and the loser receives the contention reason.
#[test]
fn sibling_worktrees_compete_for_one_reservation() {
    let repo = scratch("race-repo");
    make_repo(&repo);
    let wt_a = scratch("race-wta");
    let wt_b = scratch("race-wtb");
    add_worktree(&repo, "claims-a", &wt_a);
    add_worktree(&repo, "claims-b", &wt_b);

    let run_claim = |cwd: PathBuf, actor: &'static str| {
        std::thread::spawn(move || {
            let output = run(
                &cwd,
                &[
                    "task", "claim", "TASK-1", "--actor", actor, "--ttl", "3600", "--json",
                ],
            );
            (actor, output)
        })
    };
    let alice = run_claim(wt_a.clone(), "alice");
    let bob = run_claim(wt_b.clone(), "bob");
    let results = [
        alice.join().expect("alice thread"),
        bob.join().expect("bob thread"),
    ];

    let winners: Vec<&(&str, Output)> = results
        .iter()
        .filter(|(_, output)| output.status.success())
        .collect();
    assert_eq!(
        winners.len(),
        1,
        "exactly one sibling worktree may hold the reservation: {} / {}",
        stdout(&results[0].1),
        stdout(&results[1].1)
    );
    let (winner_actor, winner_output) = winners[0];
    assert_eq!(parse_json(winner_output)["generation"], json!(1));

    let (loser_actor, loser_output) = results
        .iter()
        .find(|(_, output)| !output.status.success())
        .expect("one loser");
    let motive = format!("{}{}", stdout(loser_output), stderr(loser_output));
    assert!(
        motive.contains("held by another actor"),
        "loser must receive the contention motive: {motive}"
    );

    // The loser side explains the same reservation from its own
    // worktree: held by the winner, generation 1, not eligible.
    let loser_wt = if *loser_actor == "alice" {
        &wt_a
    } else {
        &wt_b
    };
    let explained = run(
        loser_wt,
        &[
            "task",
            "explain",
            "TASK-1",
            "--actor",
            loser_actor,
            "--json",
        ],
    );
    assert!(explained.status.success(), "{}", stderr(&explained));
    let report = parse_json(&explained);
    assert_eq!(report["claimState"], json!("held-by-other"), "{report}");
    assert_eq!(
        report["claimHolderSubject"],
        json!(*winner_actor),
        "{report}"
    );
    assert_eq!(report["claimGeneration"], json!(1), "{report}");
    assert_eq!(report["eligible"], json!(false), "{report}");

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&wt_a);
    let _ = fs::remove_dir_all(&wt_b);
}

/// Criterion 2: the same human ID in two independent sources (two
/// clones) is reserved independently, and a holder name from one
/// source inherits no property in the other.
#[test]
fn same_task_id_in_two_sources_is_independent() {
    let repo = scratch("src-repo");
    make_repo(&repo);
    let clone2 = scratch("src-clone2");
    let _ = fs::remove_dir_all(&clone2);
    // Clone from outside the source repository: git refuses the
    // operation with the source itself as working directory.
    git(
        clone2.parent().expect("clone parent"),
        &[
            "clone",
            "-q",
            repo.to_str().expect("utf8"),
            clone2.to_str().expect("utf8"),
        ],
    );

    let first = claim(&repo, "alice");
    assert!(first.status.success(), "{}", stderr(&first));
    assert_eq!(parse_json(&first)["generation"], json!(1));

    // Same TASK-1 in the other clone: an independent reservation.
    let second = claim(&clone2, "bob");
    assert!(
        second.status.success(),
        "second source must reserve independently: {}",
        stderr(&second)
    );
    assert_eq!(parse_json(&second)["generation"], json!(1));

    // Alice holds generation 1 in the first source; the same name in
    // the second source contends against bob and cannot renew his
    // generation 1 either: no property is inherited across sources.
    let alice_in_second = claim(&clone2, "alice");
    assert!(!alice_in_second.status.success());
    assert!(
        stderr(&alice_in_second).contains("held by another actor"),
        "{}",
        stderr(&alice_in_second)
    );
    let alice_renew_second = run(
        &clone2,
        &[
            "task",
            "renew",
            "TASK-1",
            "--actor",
            "alice",
            "--generation",
            "1",
            "--ttl",
            "3600",
            "--json",
        ],
    );
    assert!(!alice_renew_second.status.success());
    assert!(
        stderr(&alice_renew_second).contains("not the claim holder"),
        "{}",
        stderr(&alice_renew_second)
    );

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&clone2);
}

/// Criterion 3 (compatibility): a reservation written under the
/// legacy per-checkout `.locks` location keeps governing the
/// checkout that wrote it — it contends for successors and its
/// holder renews it at the same generation there — without being
/// converted into a global reservation: only the first shared
/// write makes it contend across sibling worktrees.
#[test]
fn legacy_reservation_stays_valid_and_holder_renews_it() {
    let repo = scratch("legacy-repo");
    make_repo(&repo);
    let wt_a = scratch("legacy-wta");
    let wt_b = scratch("legacy-wtb");
    add_worktree(&repo, "legacy-a", &wt_a);
    add_worktree(&repo, "legacy-b", &wt_b);
    seed_legacy_claim(&wt_a, "alice", 1, now_secs() + 3_600);

    let bob_home = claim(&wt_a, "bob");
    assert!(
        !bob_home.status.success(),
        "legacy reservation must contend at home: {}",
        stdout(&bob_home)
    );
    assert!(
        stderr(&bob_home).contains("held by another actor"),
        "{}",
        stderr(&bob_home)
    );

    let renewed = run(
        &wt_a,
        &[
            "task",
            "renew",
            "TASK-1",
            "--actor",
            "alice",
            "--generation",
            "1",
            "--ttl",
            "3600",
            "--json",
        ],
    );
    assert!(
        renewed.status.success(),
        "holder renews her legacy reservation: {}",
        stderr(&renewed)
    );
    assert_eq!(parse_json(&renewed)["generation"], json!(1));

    // The renew was the first shared write: the sibling contends now.
    let bob_sibling = claim(&wt_b, "bob");
    assert!(
        !bob_sibling.status.success(),
        "shared reservation must contend in the sibling: {}",
        stdout(&bob_sibling)
    );
    assert!(
        stderr(&bob_sibling).contains("held by another actor"),
        "{}",
        stderr(&bob_sibling)
    );

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&wt_a);
    let _ = fs::remove_dir_all(&wt_b);
}

/// Criterion 3 (fencing): a successor continues the legacy
/// generation sequence at home (generation 2, never reset), the
/// shared record then fences the old holder's renewals and
/// releases as stale from any sibling worktree, while the
/// successor renews and re-claims normally across worktrees.
#[test]
fn succession_across_worktrees_fences_old_token() {
    let repo = scratch("succ-repo");
    make_repo(&repo);
    let wt_a = scratch("succ-wta");
    let wt_b = scratch("succ-wtb");
    add_worktree(&repo, "succ-a", &wt_a);
    add_worktree(&repo, "succ-b", &wt_b);
    seed_legacy_claim(&wt_a, "alice", 1, now_secs() + 1);
    std::thread::sleep(std::time::Duration::from_millis(1_300));

    let bob = claim(&wt_a, "bob");
    assert!(bob.status.success(), "successor claims: {}", stderr(&bob));
    assert_eq!(parse_json(&bob)["generation"], json!(2));

    // The successor's own renew from the sibling keeps generation 2.
    let bob_renew_sibling = run(
        &wt_b,
        &[
            "task",
            "renew",
            "TASK-1",
            "--actor",
            "bob",
            "--generation",
            "2",
            "--ttl",
            "3600",
            "--json",
        ],
    );
    assert!(
        bob_renew_sibling.status.success(),
        "{}",
        stderr(&bob_renew_sibling)
    );
    assert_eq!(parse_json(&bob_renew_sibling)["generation"], json!(2));

    let stale_renew = run(
        &wt_a,
        &[
            "task",
            "renew",
            "TASK-1",
            "--actor",
            "alice",
            "--generation",
            "1",
            "--ttl",
            "3600",
            "--json",
        ],
    );
    assert!(!stale_renew.status.success());
    assert!(
        stderr(&stale_renew).contains("stale claim generation"),
        "{}",
        stderr(&stale_renew)
    );

    let stale_release = run(
        &wt_b,
        &[
            "task",
            "release",
            "TASK-1",
            "--actor",
            "alice",
            "--generation",
            "1",
            "--json",
        ],
    );
    assert!(!stale_release.status.success());
    assert!(
        stderr(&stale_release).contains("stale claim generation"),
        "{}",
        stderr(&stale_release)
    );

    let bob_renew = run(
        &wt_b,
        &[
            "task",
            "renew",
            "TASK-1",
            "--actor",
            "bob",
            "--generation",
            "2",
            "--ttl",
            "3600",
            "--json",
        ],
    );
    assert!(bob_renew.status.success(), "{}", stderr(&bob_renew));
    assert_eq!(parse_json(&bob_renew)["generation"], json!(2));

    let _ = fs::remove_dir_all(&repo);
    let _ = fs::remove_dir_all(&wt_a);
    let _ = fs::remove_dir_all(&wt_b);
}
