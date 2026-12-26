//! Recorrido integration tests for HDB-81 (DIST-GIT3): push
//! requested, confirmed and integrated stay distinct per ref,
//! with real temporary Git repositories and real bare remotes
//! over `file://` — pre-push records intention only, a proven
//! rejection differs from a disconnect outcome, a multi-ref
//! push keeps per-ref states, a repeated webhook and a later
//! explicit query converge on one attempt, and a confirmed push
//! neither integrates nor closes the task.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::git_events::{
    load_git_push_registry, record_provider_push_event, ProviderPushEvent,
};
use hodei_boards_core::PushRefState;
use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb81-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("create temp dir");
    root
}

fn config() -> String {
    "project_name: \"Push Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: false\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n"
        .to_string()
}

const TASK_FILE: &str = "---\nid: TASK-1\ntitle: Push Publication\nstatus: In Progress\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Push states distinguish intention and result\n<!-- AC:END -->\n";

fn isolated(command: &mut Command) -> &mut Command {
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
}

/// Git with hooks disabled: arranges history without events.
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

/// Git with the real local hook chain: the scenario under test.
fn git_real(project: &Path, args: &[&str]) -> Output {
    let mut command = Command::new("git");
    command
        .current_dir(project)
        .args(["-c", "commit.gpgsign=false"])
        .args(args);
    isolated(&mut command).output().expect("run git")
}

fn assert_success(output: &Output, what: &str) {
    assert!(
        output.status.success(),
        "{what} failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git_setup_ok(project: &Path, args: &[&str]) {
    assert_success(&git_setup(project, args), &format!("git setup {args:?}"));
}

fn git_real_ok(project: &Path, args: &[&str]) -> Output {
    let output = git_real(project, args);
    assert_success(&output, &format!("git {args:?}"));
    output
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn git_text(project: &Path, args: &[&str]) -> String {
    let output = git_setup(project, args);
    assert_success(&output, &format!("git {args:?}"));
    stdout(&output).trim().to_string()
}

fn run_with_env(cwd: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .current_dir(cwd)
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE")
        .env("NO_COLOR", "1")
        .args(args);
    isolated(&mut command).output().expect("run hodei-boards")
}

fn run(project: &Path, args: &[&str]) -> Output {
    run_with_env(project, args)
}

fn reconcile(project: &Path) -> Value {
    let output = run(project, &["hooks", "reconcile", "--json"]);
    assert!(
        output.status.success(),
        "hooks reconcile: {}\n{}",
        stdout(&output),
        stderr(&output)
    );
    serde_json::from_str(&stdout(&output)).expect("reconcile JSON")
}

fn verify_pushes(project: &Path) -> Value {
    let output = run(project, &["hooks", "verify-pushes", "--json"]);
    assert!(
        output.status.success(),
        "hooks verify-pushes: {}\n{}",
        stdout(&output),
        stderr(&output)
    );
    serde_json::from_str(&stdout(&output)).expect("verify-pushes JSON")
}

/// One scenario: a bare `file://` remote and a Boards project
/// clone with the managed hook chain installed.
struct Fixture {
    project: PathBuf,
    bare: PathBuf,
    bare_url: String,
}

fn fixture(tag: &str) -> Fixture {
    let root = unique_dir(tag);
    let bare = root.join("bare.git");
    let mut init_bare = Command::new("git");
    init_bare.current_dir(&root).arg("init").args([
        "-q",
        "--bare",
        "-b",
        "main",
        bare.to_str().expect("bare path is UTF-8"),
    ]);
    assert_success(
        &isolated(&mut init_bare).output().expect("init bare"),
        "git init --bare",
    );
    let bare_url = format!("file://{}", bare.display());

    let project = root.join("project");
    for dir in ["backlog/tasks", "backlog/drafts"] {
        fs::create_dir_all(project.join(dir)).expect("project dirs");
    }
    fs::write(project.join("backlog/config.yml"), config()).expect("config");
    fs::write(project.join("backlog/tasks/TASK-1.md"), TASK_FILE).expect("task file");
    git_setup_ok(&project, &["init", "-q", "-b", "main"]);
    git_setup_ok(&project, &["config", "user.name", "Hodei Test"]);
    git_setup_ok(&project, &["config", "user.email", "test@example.invalid"]);
    fs::write(project.join("f.txt"), "base\n").expect("base file");
    git_setup_ok(&project, &["add", "-A"]);
    git_setup_ok(
        &project,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );
    git_setup_ok(&project, &["remote", "add", "origin", &bare_url]);
    let install = run(&project, &["hooks", "install"]);
    assert!(
        install.status.success(),
        "hooks install: {}",
        stderr(&install)
    );
    Fixture {
        project,
        bare,
        bare_url,
    }
}

/// Commits one change on `branch` (hooks disabled) and returns
/// the new tip.
fn commit_on_branch(project: &Path, branch: &str, file: &str, content: &str) -> String {
    git_setup_ok(project, &["checkout", "-q", branch]);
    fs::write(project.join(file), content).expect("write change");
    git_setup_ok(project, &["add", file]);
    git_setup_ok(
        project,
        &[
            "commit",
            "-q",
            "--no-verify",
            "-m",
            &format!("feat: {file}"),
        ],
    );
    git_text(project, &["rev-parse", "HEAD"])
}

fn new_branch(project: &Path, branch: &str) {
    git_setup_ok(project, &["checkout", "-q", "-b", branch]);
}

/// Independent oracle: what the bare remote really holds.
fn bare_ref(fixture: &Fixture, remote_ref: &str) -> Option<String> {
    let output = git_setup(
        &fixture.project,
        &["ls-remote", "--", &fixture.bare_url, remote_ref],
    );
    assert_success(&output, "git ls-remote oracle");
    stdout(&output).lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        match (fields.next(), fields.next()) {
            (Some(commit), Some(name)) if name == remote_ref => Some(commit.to_string()),
            _ => None,
        }
    })
}

fn registry_pushes(project: &Path) -> Vec<hodei_boards_core::PushPublication> {
    load_git_push_registry(&project.join(".git")).expect("load push registry")
}

fn state_of(
    pushes: &[hodei_boards_core::PushPublication],
    remote_ref: &str,
    expected: &str,
) -> PushRefState {
    pushes
        .iter()
        .flat_map(|push| push.refs.iter())
        .find(|record| record.remote_ref == remote_ref && record.expected_commit == expected)
        .map(|record| record.state)
        .unwrap_or_else(|| panic!("no push ref {remote_ref} at {expected} in {pushes:?}"))
}

fn provider_event(fixture: &Fixture, remote_ref: &str, commit: &str, authenticated: bool) -> bool {
    record_provider_push_event(
        &fixture.project,
        &ProviderPushEvent {
            event_id: "evt-push-1".to_string(),
            remote_locator: fixture.bare_url.clone(),
            remote_ref: remote_ref.to_string(),
            commit: commit.to_string(),
            authenticated,
        },
    )
    .expect("record provider push event")
}

/// Clones the bare remote aside and lands one commit on
/// `branch` there, so the project copy diverges (non-fast-forward).
fn diverge_remote(fixture: &Fixture, branch: &str, file: &str) -> String {
    let other = fixture.bare.parent().expect("bare parent").join("other");
    let mut clone = Command::new("git");
    clone
        .current_dir(fixture.bare.parent().expect("bare parent"))
        .args(["clone", "-q", &fixture.bare_url, "other"]);
    assert_success(
        &isolated(&mut clone).output().expect("clone other"),
        "git clone other",
    );
    git_setup_ok(&other, &["config", "user.name", "Other Writer"]);
    git_setup_ok(&other, &["config", "user.email", "other@example.invalid"]);
    git_setup_ok(&other, &["checkout", "-q", branch]);
    fs::write(other.join(file), "remote advancement\n").expect("write divergence");
    git_setup_ok(&other, &["add", file]);
    git_setup_ok(
        &other,
        &[
            "commit",
            "-q",
            "--no-verify",
            "-m",
            "feat: remote advancement",
        ],
    );
    git_setup_ok(&other, &["push", "-q", "origin", branch]);
    git_text(&other, &["rev-parse", "HEAD"])
}

#[test]
fn pre_push_intention_never_publishes_and_webhook_then_query_converge() {
    let fixture = fixture("intention");
    new_branch(&fixture.project, "feature/push-test");
    let tip = commit_on_branch(
        &fixture.project,
        "feature/push-test",
        "feat.txt",
        "feature\n",
    );
    let remote_ref = "refs/heads/feature/push-test";

    git_real_ok(
        &fixture.project,
        &["push", "-q", "origin", "feature/push-test"],
    );
    // The push really landed on the bare remote...
    assert_eq!(
        bare_ref(&fixture, remote_ref).as_deref(),
        Some(tip.as_str())
    );

    // ...but the pre-push intention alone publishes nothing.
    let report = reconcile(&fixture.project);
    let pushes = report["pushes"].as_array().expect("pushes array");
    assert_eq!(pushes.len(), 1, "one attempt: {pushes:?}");
    assert_eq!(pushes[0]["refs"][0]["state"], "requested");
    assert_eq!(report["pushes_added"], 1);
    let again = reconcile(&fixture.project);
    assert_eq!(again["pushes"].as_array().expect("pushes").len(), 1);
    assert_eq!(
        again["pushes_added"], 0,
        "reconciling again duplicates nothing"
    );

    // An unauthenticated webhook confirms nothing.
    assert!(!provider_event(&fixture, remote_ref, &tip, false));
    let pushes = registry_pushes(&fixture.project);
    assert_eq!(state_of(&pushes, remote_ref, &tip), PushRefState::Requested);

    // The authenticated webhook confirms the same attempt.
    assert!(!provider_event(&fixture, remote_ref, &tip, true));
    let pushes = registry_pushes(&fixture.project);
    assert_eq!(pushes.len(), 1);
    assert_eq!(state_of(&pushes, remote_ref, &tip), PushRefState::Confirmed);
    let record = &pushes[0].refs[0];
    assert_eq!(record.provider_event_ids, vec!["evt-push-1".to_string()]);
    assert_eq!(record.confirmed_by.as_deref(), Some("provider-event"));

    // A repeated delivery is a no-op, and the later explicit
    // query converges on the same single record.
    assert!(!provider_event(&fixture, remote_ref, &tip, true));
    let verified = verify_pushes(&fixture.project);
    assert_eq!(verified["pushes"].as_array().expect("pushes").len(), 1);
    assert_eq!(verified["transitions"], 0);
    let pushes = registry_pushes(&fixture.project);
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0].refs[0].provider_event_ids.len(), 1);
    assert_eq!(state_of(&pushes, remote_ref, &tip), PushRefState::Confirmed);
}

#[test]
fn explicit_query_confirms_without_webhook_and_push_never_closes_task() {
    let fixture = fixture("query");
    new_branch(&fixture.project, "feature/push-test");
    let tip = commit_on_branch(
        &fixture.project,
        "feature/push-test",
        "feat.txt",
        "feature\n",
    );
    let remote_ref = "refs/heads/feature/push-test";
    let task_bytes_before =
        fs::read(fixture.project.join("backlog/tasks/TASK-1.md")).expect("task bytes");

    git_real_ok(
        &fixture.project,
        &["push", "-q", "origin", "feature/push-test"],
    );
    reconcile(&fixture.project);

    // No webhook at all: the explicit query verifies the destination.
    let verified = verify_pushes(&fixture.project);
    assert_eq!(verified["queries_run"], 1);
    assert_eq!(verified["transitions"], 1);
    let pushes = registry_pushes(&fixture.project);
    assert_eq!(state_of(&pushes, remote_ref, &tip), PushRefState::Confirmed);
    assert_eq!(
        pushes[0].refs[0].confirmed_by.as_deref(),
        Some("remote-reference")
    );

    // Confirmed is not integrated, and the task is untouched.
    assert_ne!(
        state_of(&pushes, remote_ref, &tip),
        PushRefState::Integrated
    );
    let task_bytes_after =
        fs::read(fixture.project.join("backlog/tasks/TASK-1.md")).expect("task bytes");
    assert_eq!(task_bytes_before, task_bytes_after);
    assert!(
        String::from_utf8_lossy(&task_bytes_after).contains("status: In Progress"),
        "a confirmed push must not close the task"
    );

    // Repeating the query converges without transitions.
    let verified = verify_pushes(&fixture.project);
    assert_eq!(verified["transitions"], 0);
    assert_eq!(verified["pushes"].as_array().expect("pushes").len(), 1);
}

#[test]
fn proven_rejection_is_distinct_from_unknown_and_never_published() {
    let fixture = fixture("rejection");
    new_branch(&fixture.project, "feature/push-test");
    let first_tip = commit_on_branch(&fixture.project, "feature/push-test", "feat.txt", "v1\n");
    let remote_ref = "refs/heads/feature/push-test";
    git_real_ok(
        &fixture.project,
        &["push", "-q", "origin", "feature/push-test"],
    );

    let remote_tip = diverge_remote(&fixture, "feature/push-test", "remote.txt");
    let local_tip = commit_on_branch(
        &fixture.project,
        "feature/push-test",
        "local.txt",
        "local\n",
    );

    // The real push is refused non-fast-forward by the remote.
    let push = git_real(&fixture.project, &["push", "origin", "feature/push-test"]);
    assert!(!push.status.success(), "divergent push must fail");
    let stderr_lower = stderr(&push).to_lowercase();
    assert!(
        stderr_lower.contains("rejected") || stderr_lower.contains("non-fast-forward"),
        "push stderr should name the rejection: {stderr_lower}"
    );

    reconcile(&fixture.project);
    let pushes = registry_pushes(&fixture.project);
    assert_eq!(
        state_of(&pushes, remote_ref, &local_tip),
        PushRefState::Requested
    );

    verify_pushes(&fixture.project);
    let pushes = registry_pushes(&fixture.project);
    let rejected = state_of(&pushes, remote_ref, &local_tip);
    assert_eq!(rejected, PushRefState::Rejected);
    assert_eq!(rejected.as_str(), "rejected");
    assert_ne!(rejected, PushRefState::Unknown);
    assert_ne!(rejected, PushRefState::Confirmed);
    // The bare remote still holds only the other writer's commit.
    assert_eq!(
        bare_ref(&fixture, remote_ref).as_deref(),
        Some(remote_tip.as_str())
    );
    // The superseded first intention now reads unknown (the
    // remote shows a third commit), never confirmed.
    assert_eq!(
        state_of(&pushes, remote_ref, &first_tip),
        PushRefState::Unknown
    );
}

#[test]
fn disconnect_stays_unknown_until_the_query_reconciles() {
    let fixture = fixture("disconnect");
    new_branch(&fixture.project, "feature/push-test");
    let tip = commit_on_branch(
        &fixture.project,
        "feature/push-test",
        "feat.txt",
        "feature\n",
    );
    let remote_ref = "refs/heads/feature/push-test";

    git_real_ok(
        &fixture.project,
        &["push", "-q", "origin", "feature/push-test"],
    );
    reconcile(&fixture.project);

    // The remote vanishes before any verification: no
    // definitive answer, so the outcome is unknown — the
    // timeout/failure path never reads as a publication.
    let away = fixture.bare.with_extension("git.away");
    fs::rename(&fixture.bare, &away).expect("move bare away");
    let verified = verify_pushes(&fixture.project);
    assert_eq!(verified["queries_run"], 1);
    let pushes = registry_pushes(&fixture.project);
    let unknown = state_of(&pushes, remote_ref, &tip);
    assert_eq!(unknown, PushRefState::Unknown);
    assert_ne!(unknown, PushRefState::Confirmed);
    assert_ne!(unknown, PushRefState::Rejected);

    let verified = verify_pushes(&fixture.project);
    assert_eq!(verified["transitions"], 0);
    assert_eq!(
        state_of(&registry_pushes(&fixture.project), remote_ref, &tip),
        PushRefState::Unknown
    );

    // The remote returns: the same attempt now confirms.
    fs::rename(&away, &fixture.bare).expect("restore bare");
    verify_pushes(&fixture.project);
    let pushes = registry_pushes(&fixture.project);
    assert_eq!(pushes.len(), 1);
    assert_eq!(state_of(&pushes, remote_ref, &tip), PushRefState::Confirmed);
}

#[test]
fn multi_ref_push_partial_success_keeps_per_ref_states() {
    let fixture = fixture("partial");
    new_branch(&fixture.project, "feature/b");
    let b_first = commit_on_branch(&fixture.project, "feature/b", "b.txt", "b1\n");
    git_real_ok(&fixture.project, &["push", "-q", "origin", "feature/b"]);
    // Settle the first b attempt so the multi-ref verify below
    // counts only its own two transitions.
    reconcile(&fixture.project);
    verify_pushes(&fixture.project);
    assert_eq!(
        state_of(
            &registry_pushes(&fixture.project),
            "refs/heads/feature/b",
            &b_first
        ),
        PushRefState::Confirmed
    );
    let b_remote_tip = diverge_remote(&fixture, "feature/b", "b-remote.txt");
    let b_local_tip = commit_on_branch(&fixture.project, "feature/b", "b.txt", "b2 local\n");
    git_setup_ok(&fixture.project, &["checkout", "-q", "main"]);
    new_branch(&fixture.project, "feature/a");
    let a_tip = commit_on_branch(&fixture.project, "feature/a", "a.txt", "a\n");

    // One push command, two refs: a lands, b is refused.
    let push = git_real(
        &fixture.project,
        &["push", "origin", "feature/a", "feature/b"],
    );
    assert!(
        !push.status.success(),
        "the b ref must fail the push command"
    );
    assert_eq!(
        bare_ref(&fixture, "refs/heads/feature/a").as_deref(),
        Some(a_tip.as_str())
    );
    assert_eq!(
        bare_ref(&fixture, "refs/heads/feature/b").as_deref(),
        Some(b_remote_tip.as_str())
    );

    reconcile(&fixture.project);
    let pushes = registry_pushes(&fixture.project);
    let attempt = pushes
        .iter()
        .find(|push| {
            push.refs
                .iter()
                .any(|record| record.expected_commit == a_tip)
        })
        .expect("multi-ref attempt");
    assert_eq!(attempt.refs.len(), 2, "one attempt carries both refs");
    assert_eq!(
        attempt.state_of("refs/heads/feature/a"),
        Some(PushRefState::Requested)
    );
    assert_eq!(
        attempt.state_of("refs/heads/feature/b"),
        Some(PushRefState::Requested)
    );

    let verified = verify_pushes(&fixture.project);
    assert_eq!(verified["transitions"], 2);
    let pushes = registry_pushes(&fixture.project);
    let attempt = pushes
        .iter()
        .find(|push| {
            push.refs
                .iter()
                .any(|record| record.expected_commit == a_tip)
        })
        .expect("multi-ref attempt");
    assert_eq!(
        attempt.state_of("refs/heads/feature/a"),
        Some(PushRefState::Confirmed)
    );
    assert_eq!(
        attempt.state_of("refs/heads/feature/b"),
        Some(PushRefState::Rejected)
    );
    assert_eq!(
        state_of(&pushes, "refs/heads/feature/b", &b_local_tip),
        PushRefState::Rejected
    );
}

#[test]
fn webhook_before_reconcile_converges_with_the_intention() {
    let fixture = fixture("webhook-first");
    new_branch(&fixture.project, "feature/push-test");
    let tip = commit_on_branch(
        &fixture.project,
        "feature/push-test",
        "feat.txt",
        "feature\n",
    );
    let remote_ref = "refs/heads/feature/push-test";

    git_real_ok(
        &fixture.project,
        &["push", "-q", "origin", "feature/push-test"],
    );

    // The webhook lands before the intention is reconciled.
    assert!(provider_event(&fixture, remote_ref, &tip, true));
    let pushes = registry_pushes(&fixture.project);
    assert_eq!(pushes.len(), 1);
    assert_eq!(state_of(&pushes, remote_ref, &tip), PushRefState::Confirmed);

    // Reconciliation merges the intention into that same
    // attempt instead of creating a second record.
    let report = reconcile(&fixture.project);
    assert_eq!(report["pushes"].as_array().expect("pushes").len(), 1);
    assert_eq!(report["pushes_added"], 0);
    let pushes = registry_pushes(&fixture.project);
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0].remote_name.as_deref(), Some("origin"));
    assert_eq!(pushes[0].refs[0].previous_remote_commit, "0".repeat(40));
    assert_eq!(state_of(&pushes, remote_ref, &tip), PushRefState::Confirmed);

    // And the explicit query afterwards still converges.
    verify_pushes(&fixture.project);
    assert_eq!(registry_pushes(&fixture.project).len(), 1);
}

#[test]
fn integrated_only_after_a_recorded_merge_never_from_the_push() {
    let fixture = fixture("integrated");
    new_branch(&fixture.project, "feature/push-test");
    let tip = commit_on_branch(
        &fixture.project,
        "feature/push-test",
        "feat.txt",
        "feature\n",
    );
    let remote_ref = "refs/heads/feature/push-test";

    git_real_ok(
        &fixture.project,
        &["push", "-q", "origin", "feature/push-test"],
    );
    reconcile(&fixture.project);
    verify_pushes(&fixture.project);
    let pushes = registry_pushes(&fixture.project);
    assert_eq!(state_of(&pushes, remote_ref, &tip), PushRefState::Confirmed);

    // Merging locally fires the real post-merge hook; GIT2
    // records the integrated merge, and only then does the
    // confirmed ref advance. The push itself never integrated.
    git_real_ok(&fixture.project, &["checkout", "-q", "main"]);
    git_real_ok(
        &fixture.project,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "merge feature/push-test",
            "feature/push-test",
        ],
    );
    let report = reconcile(&fixture.project);
    let links = report["links"].as_array().expect("links");
    assert!(
        links
            .iter()
            .any(|link| link["kind"] == "merge" && link["integrated"] == true),
        "recorded integrated merge expected: {links:?}"
    );
    let pushes = registry_pushes(&fixture.project);
    assert_eq!(pushes.len(), 1);
    assert_eq!(
        state_of(&pushes, remote_ref, &tip),
        PushRefState::Integrated
    );
}
