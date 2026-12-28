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
