//! Parity tests for HDB-378: `task change withdraw` on the CLI
//! with the same semantics as the HTTP route, and the live claim
//! summary on `task board-cards` (text and JSON) matching the
//! local API enrichment. MCP coverage lives in
//! `tests/mcp_stdio/proposals.rs`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{json, Value};

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE");
    command
}

fn temporary(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "hodei-boards-hdb378-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("create temporary directory");
    base
}

fn write_project(root: &Path) {
    let backlog = root.join("backlog");
    for folder in ["tasks", "drafts", "archive/tasks", ".locks"] {
        fs::create_dir_all(backlog.join(folder)).expect("create project folder");
    }
    fs::write(
        backlog.join("config.yml"),
        "project_name: \"Parity 378\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
}

fn write_task(root: &Path, id: &str, title: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n"
    );
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    fs::write(&path, content).expect("write task");
    path
}

fn run_cli(cwd: &Path, args: &[&str]) -> Output {
    binary()
        .current_dir(cwd)
        .env("NO_COLOR", "1")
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

fn cli_json(output: &Output) -> Value {
    serde_json::from_str(stdout(output).trim()).expect("cli json output")
}

fn preview_token(root: &Path, actor: &str, task_id: &str, title: &str) -> String {
    let items = json!([{ "taskId": task_id, "edit": { "title": title } }]);
    let input_path = root.join(format!("preview-{task_id}.json"));
    fs::write(&input_path, json!({ "items": items }).to_string()).expect("write input");
    let previewed = run_cli(
        root,
        &[
            "task",
            "change",
            "preview",
            "--actor",
            actor,
            "--input",
            &input_path.to_string_lossy(),
            "--json",
        ],
    );
    assert!(previewed.status.success(), "{}", stdout(&previewed));
    cli_json(&previewed)["token"]
        .as_str()
        .expect("preview token")
        .to_string()
}

fn board_cards_json(root: &Path) -> Value {
    let out = run_cli(root, &["task", "board-cards", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    cli_json(&out)
}

fn card_by_id(page: &Value, id: &str) -> Value {
    page["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["taskRef"]["id"] == json!(id))
        .unwrap_or_else(|| panic!("card {id} present"))
        .clone()
}

/// AC1/AC2/AC4: CLI withdraw discards a previewed proposal
/// without applying anything, repeats idempotently, refuses a
/// foreign presenter, and never releases another actor's claim.
#[test]
fn cli_withdraw_discards_preview_without_applying_or_releasing_claims() {
    let root = temporary("withdraw");
    write_project(&root);
    let task_path = write_task(&root, "TASK-1", "Alpha");
    let _other = write_task(&root, "TASK-2", "Beta");

    // Ana holds a reservation on TASK-2; alice's proposal on
    // TASK-1 must never touch it (AC4).
    let claimed = run_cli(
        &root,
        &["task", "claim", "TASK-2", "--actor", "ana", "--json"],
    );
    assert!(claimed.status.success(), "{}", stdout(&claimed));

    let token = preview_token(&root, "alice", "TASK-1", "Proposed Title");

    // A foreign presenter cannot withdraw alice's proposal.
    let foreign = run_cli(
        &root,
        &[
            "task", "change", "withdraw", "--actor", "bob", "--token", &token, "--json",
        ],
    );
    assert!(!foreign.status.success());
    assert!(
        stderr(&foreign).contains("error:"),
        "typed presenter failure: {}",
        stderr(&foreign)
    );

    let withdrawn = run_cli(
        &root,
        &[
            "task", "change", "withdraw", "--actor", "alice", "--token", &token, "--json",
        ],
    );
    assert!(withdrawn.status.success(), "{}", stdout(&withdrawn));
    let doc = cli_json(&withdrawn);
    assert_eq!(doc["state"], json!("withdrawn"));
    assert_eq!(doc["withdrawn"]["byActor"], json!("alice"));

    // Idempotent: the same withdraw reports the same state.
    let again = run_cli(
        &root,
        &[
            "task", "change", "withdraw", "--actor", "alice", "--token", &token, "--json",
        ],
    );
    assert!(again.status.success(), "{}", stdout(&again));
    assert_eq!(cli_json(&again)["state"], json!("withdrawn"));

    // Nothing was applied: the task file keeps its original title
    // and a later apply refuses the withdrawn proposal.
    let body = fs::read_to_string(&task_path).expect("read task");
    assert!(body.contains("title: Alpha"), "task untouched: {body}");
    let applied = run_cli(
        &root,
        &[
            "task", "change", "apply", "--actor", "alice", "--token", &token, "--json",
        ],
    );
    assert!(!applied.status.success());
    assert!(
        stderr(&applied).contains("INVALID_INPUT"),
        "typed apply refusal: {}",
        stderr(&applied)
    );

    // AC4: ana's reservation on TASK-2 survives untouched.
    let page = board_cards_json(&root);
    let summary = card_by_id(&page, "TASK-2")["claimSummary"].clone();
    assert_eq!(summary["claimState"], json!("held-by-other"));
    assert_eq!(summary["claimGeneration"], json!(1));
}

/// AC2 (applied case): a fully applied proposal cannot be
/// withdrawn on the CLI; the refusal is the typed core error.
#[test]
fn cli_withdraw_refuses_applied_proposal() {
    let root = temporary("withdraw-applied");
    write_project(&root);
    let _task = write_task(&root, "TASK-1", "Alpha");

    let token = preview_token(&root, "alice", "TASK-1", "Proposed Title");
    let applied = run_cli(
        &root,
        &[
            "task", "change", "apply", "--actor", "alice", "--token", &token, "--json",
        ],
    );
    assert!(applied.status.success(), "{}", stdout(&applied));

    let withdrawn = run_cli(
        &root,
        &[
            "task", "change", "withdraw", "--actor", "alice", "--token", &token, "--json",
        ],
    );
    assert!(!withdrawn.status.success());
    let text = stderr(&withdrawn);
    assert!(text.contains("INVALID_INPUT"), "typed refusal: {text}");
    assert!(text.contains("already applied"), "refusal reason: {text}");
}

/// AC3: `task board-cards` carries the live claim summary in
/// JSON (same fields as the local API) and in plain text, while
/// unclaimed cards report `free` with null holder fields.
#[test]
fn cli_board_cards_json_and_text_carry_claim_summary() {
    let root = temporary("board-claims");
    write_project(&root);
    let _claimed = write_task(&root, "TASK-1", "Alpha");
    let _free = write_task(&root, "TASK-2", "Beta");

    let claimed = run_cli(
        &root,
        &["task", "claim", "TASK-1", "--actor", "ana", "--json"],
    );
    assert!(claimed.status.success(), "{}", stdout(&claimed));

    let page = board_cards_json(&root);
    let held = card_by_id(&page, "TASK-1")["claimSummary"].clone();
    assert_eq!(held["claimState"], json!("held-by-other"));
    let holder = held["claimHolderSubject"]
        .as_str()
        .expect("holder subject present");
    assert!(holder.contains("ana"), "holder names ana: {holder}");
    assert_eq!(held["claimGeneration"], json!(1));
    assert!(held["leaseExpiresAtUnix"].as_i64().is_some());

    let free = card_by_id(&page, "TASK-2")["claimSummary"].clone();
    assert_eq!(free["claimState"], json!("free"));
    assert_eq!(free["claimHolderSubject"], Value::Null);
    assert_eq!(free["claimGeneration"], Value::Null);
    assert_eq!(free["leaseExpiresAtUnix"], Value::Null);

    // Plain text carries the same dimension per row.
    let plain = run_cli(&root, &["task", "board-cards"]);
    assert!(plain.status.success(), "{}", stderr(&plain));
    let text = stdout(&plain);
    let held_line = text
        .lines()
        .find(|line| line.starts_with("TASK-1\t"))
        .expect("plain TASK-1 row");
    assert!(held_line.contains("held-by-other"), "{held_line}");
    assert!(held_line.contains("generation=1"), "{held_line}");
    assert!(held_line.contains("leaseExpiresAtUnix="), "{held_line}");
    let free_line = text
        .lines()
        .find(|line| line.starts_with("TASK-2\t"))
        .expect("plain TASK-2 row");
    assert!(free_line.contains("\tfree\t"), "{free_line}");
}
