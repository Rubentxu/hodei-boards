//! Recorrido integration tests for HDB-106 (REV1-GIT1): two
//! genuine attempts of equal content stay distinguishable while
//! reprocessing one occurrence produces one effect, with real
//! temporary Git repositories and a real bare remote over
//! `file://`. Covers the publish/delete/republish cycle at the
//! same HEAD, occurrence replay collapse at the recorder and the
//! consumer, empty pushes, concurrent worktrees and recorders,
//! the previous-hook veto, a large prefilled registry recorded
//! without scanning it, and legacy v2 event lines.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::git_events::load_git_push_registry;
use hodei_boards_backlog::git_hooks::{
    managed_hook_script, record_hook_event_occurrence, EventId, HookCheckoutCapture,
    HOOK_RECEIPTS_DIR,
};
use hodei_boards_core::{PushPublication, PushRefState};
use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb106-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("create temp dir");
    root
}

fn config() -> String {
    "project_name: \"Occurrence Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: false\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n"
        .to_string()
}

const TASK_FILE: &str = "---\nid: TASK-1\ntitle: Occurrences\nstatus: In Progress\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Occurrences distinguish equal attempts\n<!-- AC:END -->\n";

const PREV_VETO: &str = "#!/bin/sh\n{ printf 'prev-args: %s\\n' \"$*\"; printf 'prev-stdin: '; cat; } >> prev.log\necho veto-message >&2\nexit 3\n";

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

fn fixture(tag: &str, previous_veto: bool) -> Fixture {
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
    if previous_veto {
        let hook = project.join(".git/hooks/pre-push");
        fs::write(&hook, PREV_VETO).expect("previous veto hook");
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("chmod veto");
    }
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

/// Deletes a ref directly in the bare remote (no client hook):
/// the remote-side half of the publish/delete/republish cycle.
fn delete_bare_ref(fixture: &Fixture, remote_ref: &str) {
    let mut command = Command::new("git");
    command
        .current_dir(fixture.bare.parent().expect("bare parent"))
        .arg(format!("--git-dir={}", fixture.bare.display()))
        .args(["update-ref", "-d", remote_ref]);
    assert_success(
        &isolated(&mut command).output().expect("delete bare ref"),
        "git update-ref -d on the bare remote",
    );
}

fn registry_pushes(project: &Path) -> Vec<PushPublication> {
    load_git_push_registry(&project.join(".git")).expect("load push registry")
}

fn state_of(pushes: &[PushPublication], remote_ref: &str, expected: &str) -> PushRefState {
    pushes
        .iter()
        .flat_map(|push| push.refs.iter())
        .find(|record| record.remote_ref == remote_ref && record.expected_commit == expected)
        .map(|record| record.state)
        .unwrap_or_else(|| panic!("no push ref {remote_ref} at {expected} in {pushes:?}"))
}

fn log_path(project: &Path) -> PathBuf {
    project.join(".git/hodei-boards/hook-events.log")
}

fn log_lines(project: &Path) -> Vec<String> {
    match fs::read_to_string(log_path(project)) {
        Ok(content) => content.lines().map(str::to_string).collect(),
        Err(_) => Vec::new(),
    }
}

fn pre_push_lines(project: &Path) -> Vec<String> {
    log_lines(project)
        .into_iter()
        .filter(|line| line.contains("\tpre-push\t"))
        .collect()
}

fn fields_of(line: &str) -> Vec<&str> {
    line.split('\t').collect()
}

/// Invokes an installed hook directly, the way Git would.
fn invoke_hook(project: &Path, hook: &str, args: &[&str], stdin: &[u8]) -> Output {
    let mut command = Command::new(project.join(format!(".git/hooks/{hook}")));
    command
        .current_dir(project)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    isolated(&mut command);
    let mut child = command.spawn().expect("spawn hook");
    child
        .stdin
        .take()
        .expect("hook stdin")
        .write_all(stdin)
        .expect("write hook stdin");
    child.wait_with_output().expect("hook output")
}

fn append_log_line(project: &Path, line: &str) {
    let path = log_path(project);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("state dir");
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("open event log");
    file.write_all(format!("{line}\n").as_bytes())
        .expect("append event line");
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[test]
fn publish_delete_recreate_same_head_keeps_two_distinguishable_attempts() {
    let fixture = fixture("recreate", false);
    new_branch(&fixture.project, "feature/occ-test");
    let tip = commit_on_branch(
        &fixture.project,
        "feature/occ-test",
        "feat.txt",
        "feature\n",
    );
    let remote_ref = "refs/heads/feature/occ-test";

    // First genuine publication of the commit.
    git_real_ok(
        &fixture.project,
        &["push", "-q", "origin", "feature/occ-test"],
    );
    assert_eq!(
        bare_ref(&fixture, remote_ref).as_deref(),
        Some(tip.as_str())
    );
    let report = reconcile(&fixture.project);
    assert_eq!(report["pushes"].as_array().expect("pushes").len(), 1);
    assert_eq!(report["pushes_added"], 1);
    let verified = verify_pushes(&fixture.project);
    assert_eq!(verified["transitions"], 1, "first attempt confirms");

    // Delete the ref in the remote and republish the same HEAD:
    // equal content, a second genuine occurrence (HDB-106 AC1).
    delete_bare_ref(&fixture, remote_ref);
    assert_eq!(bare_ref(&fixture, remote_ref), None);
    git_real_ok(
        &fixture.project,
        &["push", "-q", "origin", "feature/occ-test"],
    );
    assert_eq!(
        bare_ref(&fixture, remote_ref).as_deref(),
        Some(tip.as_str())
    );

    let lines = pre_push_lines(&fixture.project);
    assert_eq!(lines.len(), 2, "two occurrences recorded: {lines:?}");
    let first = fields_of(&lines[0]);
    let second = fields_of(&lines[1]);
    assert_eq!(first[0], "v3");
    assert_eq!(second[0], "v3");
    assert_ne!(first[2], second[2], "distinct EventIds: {lines:?}");
    assert_eq!(
        first[3], second[3],
        "equal content shares the semantic IdempotencyKey: {lines:?}"
    );

    let report = reconcile(&fixture.project);
    let pushes = report["pushes"].as_array().expect("pushes");
    assert_eq!(pushes.len(), 2, "two attempts survive: {pushes:?}");
    assert_eq!(report["pushes_added"], 1, "the republication adds one");
    let ids: BTreeSet<&str> = pushes
        .iter()
        .map(|push| push["id"].as_str().expect("attempt id"))
        .collect();
    assert_eq!(ids.len(), 2, "attempt identities differ: {pushes:?}");
    let logged_ids: BTreeSet<&str> = BTreeSet::from([first[2], second[2]]);
    let recorded_ids: BTreeSet<&str> = pushes
        .iter()
        .map(|push| push["eventId"].as_str().expect("recorded eventId"))
        .collect();
    assert_eq!(
        recorded_ids, logged_ids,
        "attempts carry the logged occurrences"
    );

    // Both attempts verify against the recreated remote ref.
    verify_pushes(&fixture.project);
    let pushes = registry_pushes(&fixture.project);
    assert_eq!(pushes.len(), 2);
    assert_eq!(state_of(&pushes, remote_ref, &tip), PushRefState::Confirmed);
    let confirmed = pushes
        .iter()
        .filter(|push| push.state_of(remote_ref) == Some(PushRefState::Confirmed))
        .count();
    assert_eq!(confirmed, 2, "both attempts confirmed: {pushes:?}");
}

#[test]
fn reprocessing_same_occurrence_produces_one_effect() {
    let fixture = fixture("reprocess", false);
    new_branch(&fixture.project, "feature/reproc");
    let tip = commit_on_branch(&fixture.project, "feature/reproc", "feat.txt", "x\n");
    git_real_ok(
        &fixture.project,
        &["push", "-q", "origin", "feature/reproc"],
    );

    let lines = pre_push_lines(&fixture.project);
    assert_eq!(lines.len(), 1, "one occurrence: {lines:?}");
    let event_id = fields_of(&lines[0])[2].to_string();

    let report = reconcile(&fixture.project);
    assert_eq!(report["pushes"].as_array().expect("pushes").len(), 1);
    assert_eq!(report["pushes_added"], 1);

    // Reprocessing the same occurrence at the consumer: a
    // duplicated log line (retried append) collapses by EventId.
    append_log_line(&fixture.project, &lines[0]);
    let report = reconcile(&fixture.project);
    assert_eq!(report["pushes"].as_array().expect("pushes").len(), 1);
    assert_eq!(
        report["pushes_added"], 0,
        "duplicate occurrence adds nothing"
    );

    // Reprocessing it at the recorder: the same EventId hits its
    // receipt and appends no second line (HDB-106 AC2).
    let count_before = log_lines(&fixture.project).len();
    let capture = HookCheckoutCapture::capture_at(&fixture.project);
    let zeros = "0".repeat(40);
    let stdin = format!("refs/heads/feature/reproc {tip} refs/heads/feature/reproc {zeros}\n");
    let receipt = record_hook_event_occurrence(
        &fixture.project.join(".git"),
        "pre-push",
        &tip,
        &["origin".to_string(), fixture.bare_url.clone()],
        stdin.as_bytes(),
        Some(&capture),
        &EventId::new(event_id).expect("logged id is valid"),
    )
    .expect("re-record occurrence");
    assert!(
        !receipt.recorded && receipt.duplicate,
        "receipt: {receipt:?}"
    );
    assert_eq!(log_lines(&fixture.project).len(), count_before);

    // And reconciling again still yields the single attempt.
    let report = reconcile(&fixture.project);
    assert_eq!(report["pushes"].as_array().expect("pushes").len(), 1);
    assert_eq!(report["pushes_added"], 0);
}

#[test]
fn empty_push_and_noop_ref_are_not_publications() {
    let fixture = fixture("empty", false);
    new_branch(&fixture.project, "feature/empty-test");
    let tip = commit_on_branch(&fixture.project, "feature/empty-test", "feat.txt", "x\n");
    git_real_ok(
        &fixture.project,
        &["push", "-q", "origin", "feature/empty-test"],
    );
    let report = reconcile(&fixture.project);
    assert_eq!(report["pushes"].as_array().expect("pushes").len(), 1);
    let log_before = fs::read_to_string(log_path(&fixture.project)).expect("event log");

    // Everything up-to-date: Git fires pre-push with empty stdin,
    // but nothing moves, so nothing may be recorded (HDB-106 AC2).
    let empty = git_real_ok(&fixture.project, &["push", "origin", "feature/empty-test"]);
    assert!(
        stdout(&empty).contains("Everything up-to-date")
            || stderr(&empty).contains("Everything up-to-date"),
        "expected an up-to-date push: {}{}",
        stdout(&empty),
        stderr(&empty)
    );
    assert_eq!(
        fs::read_to_string(log_path(&fixture.project)).expect("event log"),
        log_before,
        "empty push records no occurrence"
    );

    // A direct empty pre-push invocation likewise records nothing.
    let direct = invoke_hook(&fixture.project, "pre-push", &["origin", "url"], b"");
    assert_success(&direct, "direct empty pre-push");
    assert_eq!(
        fs::read_to_string(log_path(&fixture.project)).expect("event log"),
        log_before
    );

    // A crafted occurrence whose only ref already sits at the
    // previous remote commit moves nothing and creates no attempt.
    let root = canonical(&fixture.project);
    let gitdir = canonical(&fixture.project.join(".git"));
    append_log_line(
        &fixture.project,
        &format!(
            "v3\tpre-push\tevt-noop-1\tcrafted-noop-key\targs=origin {}\thead={tip}\tstdin=refs/heads/feature/empty-test {tip} refs/heads/feature/empty-test {tip}\tbranch=feature/empty-test\troot={}\tgitdir={}\tcommon={}\tdetached=0",
            fixture.bare_url,
            root.display(),
            gitdir.display(),
            gitdir.display()
        ),
    );
    let report = reconcile(&fixture.project);
    assert_eq!(report["pushes"].as_array().expect("pushes").len(), 1);
    assert_eq!(report["pushes_added"], 0, "no-op ref publishes nothing");
    assert!(
        report["diagnostics"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item
                .as_str()
                .is_some_and(|text| text.contains("nothing moves")))),
        "diagnostic explains the skip: {report}"
    );
}

#[test]
fn concurrent_worktrees_and_recorders_lose_nothing() {
    let fixture = fixture("concurrent", false);
    new_branch(&fixture.project, "feature/wt-a");
    let tip_a = commit_on_branch(&fixture.project, "feature/wt-a", "a.txt", "a\n");
    new_branch(&fixture.project, "feature/wt-b");
    let tip_b = commit_on_branch(&fixture.project, "feature/wt-b", "b.txt", "b\n");
    git_setup_ok(&fixture.project, &["checkout", "-q", "main"]);

    // A linked worktree of the same clone (shared common dir).
    let wt2 = fixture
        .project
        .parent()
        .expect("project parent")
        .join("wt2");
    git_setup_ok(
        &fixture.project,
        &[
            "worktree",
            "add",
            "-q",
            wt2.to_str().expect("wt2 path"),
            "feature/wt-b",
        ],
    );
    assert_eq!(git_text(&wt2, &["rev-parse", "HEAD"]), tip_b);
    assert_eq!(
        git_text(&fixture.project, &["rev-parse", "feature/wt-a"]),
        tip_a
    );

    // Two genuine pushes race from the two worktrees (HDB-106 AC3).
    let project_a = fixture.project.clone();
    let project_b = wt2.clone();
    let push_a =
        std::thread::spawn(move || git_real(&project_a, &["push", "-q", "origin", "feature/wt-a"]));
    let push_b =
        std::thread::spawn(move || git_real(&project_b, &["push", "-q", "origin", "feature/wt-b"]));
    assert_success(&push_a.join().expect("join push a"), "concurrent push a");
    assert_success(&push_b.join().expect("join push b"), "concurrent push b");
    assert_eq!(
        bare_ref(&fixture, "refs/heads/feature/wt-a").as_deref(),
        Some(tip_a.as_str())
    );
    assert_eq!(
        bare_ref(&fixture, "refs/heads/feature/wt-b").as_deref(),
        Some(tip_b.as_str())
    );

    let lines = pre_push_lines(&fixture.project);
    assert_eq!(lines.len(), 2, "both pushes recorded: {lines:?}");
    let mut event_ids: BTreeSet<&str> = BTreeSet::new();
    for line in &lines {
        let fields = fields_of(line);
        assert_eq!(fields[0], "v3", "line: {line}");
        assert_eq!(fields.len(), 12, "uncorrupted v3 fields: {line}");
        assert!(event_ids.insert(fields[2]), "distinct EventIds: {lines:?}");
        assert_eq!(line.matches("v3\t").count(), 1, "no merged lines: {line}");
    }
    let report = reconcile(&fixture.project);
    assert_eq!(
        report["pushes"].as_array().expect("pushes").len(),
        2,
        "both attempts reconcile: {report}"
    );

    // Concurrent Rust recorders into the same shared log: every
    // occurrence lands exactly once, no line is lost or merged.
    let common = fixture.project.join(".git");
    let mut handles = Vec::new();
    for index in 0..8 {
        let common = common.clone();
        handles.push(std::thread::spawn(move || {
            let capture = HookCheckoutCapture::capture_at(
                &common.parent().expect("project dir").to_path_buf(),
            );
            record_hook_event_occurrence(
                &common,
                "post-commit",
                &format!("head-{index}"),
                &[],
                b"",
                Some(&capture),
                &EventId::new(format!("evt-concurrent-{index}")).expect("valid id"),
            )
            .expect("concurrent record")
        }));
    }
    for handle in handles {
        let receipt = handle.join().expect("join recorder");
        assert!(
            receipt.recorded && !receipt.duplicate,
            "receipt: {receipt:?}"
        );
    }
    let all = log_lines(&fixture.project);
    assert_eq!(all.len(), 10, "2 pushes + 8 records: {all:?}");
    let concurrent: Vec<&String> = all
        .iter()
        .filter(|line| line.contains("evt-concurrent-"))
        .collect();
    assert_eq!(
        concurrent.len(),
        8,
        "every concurrent record present: {all:?}"
    );
    for line in &all {
        assert!(fields_of(line).len() >= 4, "parseable line: {line}");
        assert_eq!(line.matches("v3\t").count(), 1, "no merged lines: {line}");
    }
}

#[test]
fn previous_hook_veto_still_blocks_and_records_nothing() {
    let fixture = fixture("veto", true);
    new_branch(&fixture.project, "feature/veto-test");
    commit_on_branch(&fixture.project, "feature/veto-test", "feat.txt", "x\n");

    // The delegating chain runs the previous hook first; its veto
    // (exit 3) still blocks the push and records no occurrence.
    let push = git_real(
        &fixture.project,
        &["push", "-q", "origin", "feature/veto-test"],
    );
    assert!(
        !push.status.success(),
        "previous hook veto must block the push"
    );
    let prev_log = fs::read_to_string(fixture.project.join("prev.log")).expect("prev log");
    assert!(
        prev_log.contains("refs/heads/feature/veto-test"),
        "push stdin reached the veto hook: {prev_log}"
    );
    assert!(
        pre_push_lines(&fixture.project).is_empty(),
        "a vetoed push records no occurrence"
    );
    let report = reconcile(&fixture.project);
    assert_eq!(report["pushes"].as_array().expect("pushes").len(), 0);
}

#[test]
fn large_registry_records_by_receipt_without_scanning_the_log() {
    let fixture = fixture("large", false);
    // Prefill a large legacy registry before any real occurrence.
    let root = canonical(&fixture.project);
    let gitdir = canonical(&fixture.project.join(".git"));
    let zeros = "0".repeat(40);
    let mut prefilled = String::new();
    for index in 0..5000 {
        prefilled.push_str(&format!(
            "v2\tpre-push\tlegacy-{index:05}\targs=origin nowhere\thead={zeros}\tstdin=\tbranch=main\troot={}\tgitdir={}\tcommon={}\tdetached=0\n",
            root.display(),
            gitdir.display(),
            gitdir.display()
        ));
    }
    let state = fixture.project.join(".git/hodei-boards");
    fs::create_dir_all(&state).expect("state dir");
    fs::write(state.join("hook-events.log"), &prefilled).expect("prefill log");

    new_branch(&fixture.project, "feature/large-test");
    let tip = commit_on_branch(
        &fixture.project,
        "feature/large-test",
        "feat.txt",
        "large\n",
    );
    let remote_ref = "refs/heads/feature/large-test";
    git_real_ok(
        &fixture.project,
        &["push", "-q", "origin", "feature/large-test"],
    );
    delete_bare_ref(&fixture, remote_ref);
    git_real_ok(
        &fixture.project,
        &["push", "-q", "origin", "feature/large-test"],
    );
    assert_eq!(
        bare_ref(&fixture, remote_ref).as_deref(),
        Some(tip.as_str())
    );

    // The two genuine occurrences appended after the legacy bulk;
    // the prefilled bytes are untouched and nothing was scanned
    // away or merged (HDB-106 AC3).
    let content = fs::read_to_string(log_path(&fixture.project)).expect("event log");
    assert!(content.starts_with(&prefilled), "legacy bulk untouched");
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 5002, "5000 legacy + 2 occurrences");
    let v3: Vec<&str> = lines
        .iter()
        .filter(|line| line.starts_with("v3\t"))
        .copied()
        .collect();
    assert_eq!(v3.len(), 2, "exactly the two pushes: {v3:?}");
    assert_ne!(fields_of(v3[0])[2], fields_of(v3[1])[2]);

    // Bounded by construction, asserted structurally: the managed
    // script contains no log scan, and the Rust recorder decides
    // by receipt lookup (replaying a logged occurrence appends
    // nothing even at the tail of a 5002-line registry).
    let script = managed_hook_script("pre-push");
    assert!(!script.contains("grep"), "script must not scan the log");
    assert!(script.contains(HOOK_RECEIPTS_DIR), "script uses receipts");
    let recorded_id = fields_of(v3[1])[2].to_string();
    let count_before = lines.len();
    let capture = HookCheckoutCapture::capture_at(&fixture.project);
    let receipt = record_hook_event_occurrence(
        &fixture.project.join(".git"),
        "pre-push",
        &tip,
        &["origin".to_string(), fixture.bare_url.clone()],
        format!("{remote_ref} {tip} {remote_ref} {zeros}\n").as_bytes(),
        Some(&capture),
        &EventId::new(recorded_id).expect("logged id is valid"),
    )
    .expect("replay at registry tail");
    assert!(
        !receipt.recorded && receipt.duplicate,
        "receipt: {receipt:?}"
    );
    assert_eq!(log_lines(&fixture.project).len(), count_before);
}

#[test]
fn legacy_v2_events_still_reconcile_and_converge() {
    let fixture = fixture("legacy", false);
    new_branch(&fixture.project, "feature/legacy-v2");
    let tip = commit_on_branch(
        &fixture.project,
        "feature/legacy-v2",
        "feat.txt",
        "legacy\n",
    );
    // The ref really is on the remote (pushed without hooks, so
    // no v3 occurrence exists): only the legacy line below speaks.
    git_setup_ok(
        &fixture.project,
        &["push", "-q", "origin", "feature/legacy-v2"],
    );
    let zeros = "0".repeat(40);
    let root = canonical(&fixture.project);
    let gitdir = canonical(&fixture.project.join(".git"));
    let legacy_line = format!(
        "v2\tpre-push\tlegacy-digest-1\targs=origin {}\thead={tip}\tstdin=refs/heads/feature/legacy-v2 {tip} refs/heads/feature/legacy-v2 {zeros};\tbranch=feature/legacy-v2\troot={}\tgitdir={}\tcommon={}\tdetached=0",
        fixture.bare_url,
        root.display(),
        gitdir.display(),
        gitdir.display()
    );
    append_log_line(&fixture.project, &legacy_line);

    let report = reconcile(&fixture.project);
    let pushes = report["pushes"].as_array().expect("pushes");
    assert_eq!(pushes.len(), 1, "legacy v2 reconciles: {pushes:?}");
    assert_eq!(pushes[0]["eventDigest"], "legacy-digest-1");
    assert!(
        pushes[0].get("eventId").is_none(),
        "legacy attempts carry no occurrence identity: {pushes:?}"
    );
    assert_eq!(pushes[0]["idempotencyKey"], "legacy-digest-1");
    assert_eq!(pushes[0]["refs"][0]["state"], "requested");

    // A duplicated legacy line keeps converging semantically.
    append_log_line(&fixture.project, &legacy_line);
    let report = reconcile(&fixture.project);
    assert_eq!(report["pushes"].as_array().expect("pushes").len(), 1);
    assert_eq!(report["pushes_added"], 0);

    let verified = verify_pushes(&fixture.project);
    assert_eq!(verified["transitions"], 1, "legacy attempt verifies");
    let pushes = registry_pushes(&fixture.project);
    assert_eq!(
        state_of(&pushes, "refs/heads/feature/legacy-v2", &tip),
        PushRefState::Confirmed
    );
}
