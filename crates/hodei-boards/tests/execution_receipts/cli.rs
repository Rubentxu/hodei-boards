//! CLI tests across processes: the demo and state never touch
//! the task file, and replay/reconcile with read-only state
//! across separate binary invocations.

use super::*;

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb35-{tag}-{}-{nanos}",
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
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Execution Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn task_path(root: &Path) -> PathBuf {
    root.join("backlog/tasks/task-1 - Execution Work.md")
}

fn write_task(root: &Path) {
    fs::write(
        task_path(root),
        "---\nid: TASK-1\ntitle: Execution Work\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Execution result associates without closing\n<!-- AC:END -->\n",
    )
    .expect("write task");
}

fn run_bin(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run binary")
}

#[test]
fn cli_demo_and_state_never_touch_the_task_file() {
    let root = unique_project("cli");
    write_task(&root);
    let before = fs::read(task_path(&root)).expect("task bytes");

    let demo = run_bin(
        &root,
        &[
            "task",
            "execution",
            "demo",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(
        demo.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&demo.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&demo.stdout).expect("demo json");
    assert_eq!(report["ok"], true, "report: {report}");
    assert_eq!(report["factoryPresent"], false);
    assert_eq!(report["harness"]["mainDeliveries"], 2);
    assert_eq!(report["harness"]["mainEffects"], 1);
    assert_eq!(report["crossTenantCode"], "binding-mismatch");
    assert_eq!(report["crossActorCode"], "actor-mismatch");
    assert_eq!(report["staleCurrentResult"], serde_json::Value::Null);
    assert_eq!(fs::read(task_path(&root)).expect("after"), before);

    // Durable across processes: a fresh CLI process reads the same
    // projection; a lost response in one process stays visible.
    let issued = run_bin(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--request-id",
            "exec-cli-1",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(
        issued.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&issued.stderr)
    );
    let lost = run_bin(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            "exec-cli-1",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--lose-response",
            "--json",
        ],
    );
    assert_eq!(
        lost.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&lost.stderr)
    );
    let state = run_bin(
        &root,
        &[
            "task",
            "execution",
            "state",
            "TASK-1",
            "--request",
            "exec-cli-1",
            "--json",
        ],
    );
    assert_eq!(
        state.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&state.stderr)
    );
    let projection: serde_json::Value = serde_json::from_slice(&state.stdout).expect("state json");
    assert_eq!(projection["state"], "unknown-result");
    assert_eq!(projection["deliveryAttempts"], 1);
    assert_eq!(fs::read(task_path(&root)).expect("after"), before);
    let _ = fs::remove_dir_all(&root);
}

fn run_ok(project: &Path, args: &[&str]) -> serde_json::Value {
    let output = run_bin(project, args);
    assert_eq!(
        output.status.code(),
        Some(0),
        "args {args:?} stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("json stdout")
}

fn cli_state(project: &Path, request_id: &str) -> serde_json::Value {
    run_ok(
        project,
        &[
            "task",
            "execution",
            "state",
            "TASK-1",
            "--request",
            request_id,
            "--json",
        ],
    )
}

#[test]
fn cli_replay_reconcile_and_readonly_state_across_processes() {
    let root = unique_project("replay");
    write_task(&root);
    let before = fs::read(task_path(&root)).expect("task bytes");

    // Issue once, then deliver twice in separate invocations: the
    // second must replay the stored receipts as duplicates with
    // exit 0, without burning a new attempt or colliding.
    run_ok(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--request-id",
            "exec-cli-replay",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    let first = run_ok(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            "exec-cli-replay",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(first["delivery"]["attempt"], 1);
    assert!(first["delivery"]["verdicts"]
        .as_array()
        .expect("verdicts")
        .iter()
        .all(|v| v["verdict"] == "current"));
    let second = run_ok(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            "exec-cli-replay",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(second["delivery"]["attempt"], 1);
    assert!(
        second["delivery"]["verdicts"]
            .as_array()
            .expect("verdicts")
            .iter()
            .all(|v| v["verdict"] == "duplicate"),
        "second verdicts: {}",
        second["delivery"]["verdicts"]
    );
    let state = cli_state(&root, "exec-cli-replay");
    assert_eq!(state["deliveryAttempts"], 1);
    assert_eq!(state["receipts"].as_array().expect("receipts").len(), 2);

    // Reconcile after success: lookup finds stored receipts, no
    // new delivery attempt is journaled.
    let reconciled = run_ok(
        &root,
        &[
            "task",
            "execution",
            "reconcile",
            "TASK-1",
            "--request",
            "exec-cli-replay",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(reconciled["reconcile"]["reconciled"], true);
    assert_eq!(reconciled["reemitted"], false);
    assert_eq!(cli_state(&root, "exec-cli-replay")["deliveryAttempts"], 1);

    // Re-delivering after a lost response in a fresh process: the
    // lookup confirms this consumer holds nothing, so exactly one
    // re-emission happens and its verdicts are reported openly.
    run_ok(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--request-id",
            "exec-cli-lost",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    run_ok(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            "exec-cli-lost",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--lose-response",
            "--json",
        ],
    );
    assert_eq!(cli_state(&root, "exec-cli-lost")["state"], "unknown-result");
    let recovered = run_ok(
        &root,
        &[
            "task",
            "execution",
            "reconcile",
            "TASK-1",
            "--request",
            "exec-cli-lost",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(recovered["reconcile"]["reconciled"], true);
    assert_eq!(recovered["reemitted"], true);
    assert_eq!(
        recovered["reconcile"]["verdicts"]
            .as_array()
            .expect("verdicts")
            .len(),
        2
    );
    assert!(recovered["reconcile"]["verdicts"]
        .as_array()
        .expect("verdicts")
        .iter()
        .all(|v| v["verdict"] == "current"));
    let recovered_state = cli_state(&root, "exec-cli-lost");
    assert_eq!(recovered_state["state"], "admitted");
    assert_eq!(recovered_state["deliveryAttempts"], 2);

    // The deterministic identity excludes the actor: the same
    // binding asked by another actor collides fail-closed.
    let alice = run_ok(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    let bob = run_bin(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "bob",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(bob.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&bob.stderr).contains("already exists with different content"),
        "bob stderr: {}",
        String::from_utf8_lossy(&bob.stderr)
    );
    let _ = alice;

    assert_eq!(fs::read(task_path(&root)).expect("after"), before);
    let _ = fs::remove_dir_all(&root);

    // state without --request is read-only: on a fresh project it
    // emits nothing and fails with a clear error; after a real
    // issue it reads the deterministic request back untouched.
    let fresh = unique_project("state-readonly");
    write_task(&fresh);
    let missing = run_bin(
        &fresh,
        &[
            "task",
            "execution",
            "state",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("no execution request to read"),
        "missing stderr: {}",
        String::from_utf8_lossy(&missing.stderr)
    );
    let issued = run_ok(
        &fresh,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    let read_back = run_ok(
        &fresh,
        &[
            "task",
            "execution",
            "state",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(read_back["requestId"], issued["request"]["requestId"]);
    assert_eq!(read_back["state"], "pending");
    assert_eq!(read_back["deliveryAttempts"], 0);
    let _ = fs::remove_dir_all(&fresh);
}

#[test]
fn cli_s15_equivalent_request_reconcile_and_no_task_mutation() {
    let root = unique_project("s15");
    write_task(&root);
    let before = fs::read(task_path(&root)).expect("task bytes");

    // AC1: repeating an equivalent request preserves the exact identity and
    // replays the same journal generation instead of minting a second request.
    let first_issue = run_ok(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(first_issue["replayed"], false);
    let request_id = first_issue["request"]["requestId"]
        .as_str()
        .expect("requestId")
        .to_string();

    let repeated_issue = run_ok(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "1",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(repeated_issue["replayed"], true);
    assert_eq!(repeated_issue["request"]["requestId"], request_id);
    assert_eq!(repeated_issue["generation"], first_issue["generation"]);

    // AC1: lost response leaves unknown-result observable after restart.
    let lost = run_ok(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            &request_id,
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--lose-response",
            "--json",
        ],
    );
    assert_eq!(lost["delivery"]["responseLost"], true);
    assert_eq!(lost["projection"]["state"], "unknown-result");
    assert_eq!(lost["projection"]["unknownResult"], true);
    assert_eq!(
        lost["projection"]["receipts"]
            .as_array()
            .expect("receipts")
            .len(),
        0
    );

    let after_restart_unknown = cli_state(&root, &request_id);
    assert_eq!(after_restart_unknown["requestId"], request_id);
    assert_eq!(after_restart_unknown["state"], "unknown-result");
    assert_eq!(after_restart_unknown["unknownResult"], true);
    assert_eq!(after_restart_unknown["deliveryAttempts"], 1);

    // AC1: reconcile consults before re-emitting and resolves the request.
    let reconciled = run_ok(
        &root,
        &[
            "task",
            "execution",
            "reconcile",
            "TASK-1",
            "--request",
            &request_id,
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(reconciled["reconcile"]["reconciled"], true);
    assert_eq!(reconciled["reemitted"], true);
    assert_eq!(reconciled["delivery"]["attempt"], 2);
    assert_eq!(reconciled["harness"]["deliveries"], 1);
    assert_eq!(reconciled["harness"]["effects"], 1);
    assert_eq!(reconciled["projection"]["state"], "admitted");

    // AC1 + AC2: after restart, state shows admitted and distinguishes request
    // identity from receipt sequence ([1, 2]).
    let admitted = cli_state(&root, &request_id);
    assert_eq!(admitted["requestId"], request_id);
    assert_eq!(admitted["state"], "admitted");
    assert_eq!(admitted["unknownResult"], false);
    assert_eq!(admitted["deliveryAttempts"], 2);
    assert_eq!(admitted["currentResult"]["result"], "pass");
    let sequences: Vec<u64> = admitted["receipts"]
        .as_array()
        .expect("receipts")
        .iter()
        .map(|entry| {
            assert_eq!(entry["receipt"]["requestId"], request_id);
            entry["receipt"]["sequence"].as_u64().expect("sequence")
        })
        .collect();
    assert_eq!(sequences, vec![1, 2]);

    // AC2: re-delivering in a fresh process does not duplicate receipts or effects.
    let dup_deliver = run_ok(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            &request_id,
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(dup_deliver["delivery"]["attempt"], 2);
    assert_eq!(dup_deliver["harness"]["deliveries"], 0);
    assert_eq!(dup_deliver["harness"]["effects"], 0);
    assert!(dup_deliver["delivery"]["verdicts"]
        .as_array()
        .expect("verdicts")
        .iter()
        .all(|v| v["verdict"] == "duplicate"));
    let dup_sequences: Vec<u64> = dup_deliver["projection"]["receipts"]
        .as_array()
        .expect("receipts")
        .iter()
        .map(|entry| entry["receipt"]["sequence"].as_u64().expect("sequence"))
        .collect();
    assert_eq!(dup_sequences, vec![1, 2]);

    // AC1: a second reconcile after receipts are stored is a no-op observation.
    let reconcile_again = run_ok(
        &root,
        &[
            "task",
            "execution",
            "reconcile",
            "TASK-1",
            "--request",
            &request_id,
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(reconcile_again["reconcile"]["reconciled"], true);
    assert_eq!(reconcile_again["reemitted"], false);
    assert_eq!(reconcile_again["projection"]["deliveryAttempts"], 2);

    // AC2: result receipt never changes task status or acceptance criterion state.
    assert_eq!(fs::read(task_path(&root)).expect("after"), before);
    let view = run_bin(&root, &["task", "view", "TASK-1", "--plain"]);
    assert_eq!(
        view.status.code(),
        Some(0),
        "task view stderr: {}",
        String::from_utf8_lossy(&view.stderr)
    );
    let view_text = String::from_utf8_lossy(&view.stdout);
    assert!(
        view_text.contains("Status: ○ To Do") || view_text.contains("To Do"),
        "unexpected task view status: {view_text}"
    );
    assert!(
        view_text.contains("- [ ] #1") || !view_text.contains("[x] #1"),
        "acceptance criterion should remain unchecked: {view_text}"
    );

    let _ = fs::remove_dir_all(&root);
}
