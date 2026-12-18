//! HDB-51 (Agent Skills A10) integration: the work dossier
//! projects operational cost derived at read time from the
//! sources Boards already records — the INT-01 execution
//! journal (requests, receipts, delivery attempts), the AG-03
//! evidence store and the claim record. What no source
//! recorded is declared `unknown` with cause, never zero and
//! never estimated (AC1); wall-clock, waiting and accumulated
//! observed execution are distinct labeled metrics (AC2); a
//! source the caller is not authorized for is declared
//! `not-visible` and leaks no count, instant or identifier
//! (AC3); and reading creates no cost ledger or file (AC4).
//! CLI and the local API answer the same projection shape.

use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards::task_dossier;
use hodei_boards_core::{CostAccessInput, CostSourceAccess};
use serde_json::{json, Value};
use tower::ServiceExt;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb51-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Operational Cost Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path) -> PathBuf {
    let path = root.join("backlog/tasks/task-1 - Operational Cost.md");
    fs::write(
        &path,
        "---\nid: TASK-1\ntitle: Operational Cost\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Criterion holds\n<!-- AC:END -->\n",
    )
    .expect("write task");
    path
}

fn run(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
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

fn parse_json(output: &Output) -> Value {
    serde_json::from_str(&stdout(output))
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", stdout(output)))
}

fn run_json(project: &Path, args: &[&str]) -> Value {
    let output = run(project, args);
    assert!(output.status.success(), "{} {:?}", stderr(&output), args);
    parse_json(&output)
}

fn issue_and_deliver(root: &Path, request_id: &str, issued: &str, delivered: &str) {
    run_json(
        root,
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
            request_id,
            "--now",
            issued,
            "--json",
        ],
    );
    let delivered_json = run_json(
        root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            request_id,
            "--actor",
            "alice",
            "--now",
            delivered,
            "--json",
        ],
    );
    assert_eq!(
        delivered_json["delivery"]["responseLost"],
        json!(false),
        "delivery must observe its receipts: {delivered_json}"
    );
}

fn dossier_json(root: &Path, now: &str) -> Value {
    run_json(
        root,
        &[
            "dossier",
            "TASK-1",
            "--json",
            "--request",
            "exec-cost-a",
            "--request",
            "exec-cost-b",
            "--now",
            now,
        ],
    )
}

fn snapshot_backlog(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, prefix: &str, out: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries
            .map(|entry| entry.expect("dir entry").path())
            .collect();
        paths.sort();
        for path in paths {
            let relative = format!("{prefix}{}", path.file_name().unwrap().to_string_lossy());
            if path.is_dir() {
                walk(&path, &format!("{relative}/"), out);
            } else {
                out.insert(relative, fs::read(&path).expect("read file"));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(&root.join("backlog"), "backlog/", &mut out);
    out
}

fn cost_files_under(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, out: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase()
                .contains("cost")
            {
                out.push(path.display().to_string());
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

#[test]
fn cli_dossier_derives_cost_and_distinguishes_wall_from_accumulated() {
    // AC2: exec A waits 120s then its admitted/result receipts
    // share the delivery instant (observed span 0, derived from
    // two recorded equal instants); exec B waits 100s, same
    // shape, issued 880s later. Wall-clock (1100s across both
    // executions) therefore differs from waiting (220s) and
    // from accumulated observed execution (0s): three labeled
    // metrics, never one fused number. The reference harness
    // mints admitted and result in one consume instant; spans
    // between distinct issuer instants are exercised by the
    // pure-core fixture.
    let root = unique_project("derive");
    write_task(&root);
    issue_and_deliver(&root, "exec-cost-a", "1900000000", "1900000120");
    issue_and_deliver(&root, "exec-cost-b", "1900001000", "1900001100");
    // Two run-backed supports for the evidence dimension.
    for _ in 0..2 {
        run_json(
            &root,
            &[
                "task",
                "evidence",
                "add",
                "TASK-1",
                "--criterion",
                "1",
                "--producer",
                "runner",
                "--method",
                "cmd:true",
                "--run",
                "true",
                "--json",
            ],
        );
    }

    let view = dossier_json(&root, "1900002000");
    let cost = &view["operationalCost"];
    assert_eq!(cost["createsCostLedger"], json!(false));
    let executions = &cost["executions"];
    assert_eq!(executions["status"], json!("present"));
    assert_eq!(executions["executionCount"], json!(2));
    assert_eq!(executions["wallClockSeconds"]["status"], json!("known"));
    assert_eq!(executions["wallClockSeconds"]["seconds"], json!(1100));
    assert_eq!(
        executions["waitingSeconds"]["metric"]["seconds"],
        json!(220)
    );
    assert_eq!(executions["waitingSeconds"]["included"], json!(2));
    assert_eq!(executions["waitingSeconds"]["excluded"], json!(0));
    assert_eq!(
        executions["accumulatedObservedSeconds"]["metric"]["seconds"],
        json!(0)
    );
    assert_eq!(
        executions["accumulatedObservedSeconds"]["included"],
        json!(2)
    );
    // The three metrics genuinely differ in this fixture.
    assert_ne!(
        executions["wallClockSeconds"]["seconds"],
        executions["waitingSeconds"]["metric"]["seconds"]
    );
    assert_ne!(
        executions["wallClockSeconds"]["seconds"],
        executions["accumulatedObservedSeconds"]["metric"]["seconds"]
    );
    let entry_a = &executions["entries"][0];
    assert_eq!(entry_a["requestId"], json!("exec-cost-a"));
    assert_eq!(entry_a["deliveryAttempts"], json!(1));
    assert_eq!(entry_a["receiptCount"], json!(2));
    assert_eq!(entry_a["waitingSeconds"]["seconds"], json!(120));
    assert_eq!(entry_a["observedExecutionSeconds"]["seconds"], json!(0));
    assert_eq!(entry_a["wallSpanSeconds"]["seconds"], json!(120));
    // Recorded process duration: recorded by no source.
    assert_eq!(
        executions["recordedDurationSeconds"]["status"],
        json!("unknown")
    );
    assert!(executions["recordedDurationSeconds"]
        .get("seconds")
        .is_none());
    assert!(executions["recordedDurationSeconds"]["cause"]
        .as_str()
        .is_some_and(|cause| cause.contains("issuance instants only")));
    // Evidence dimension: present with counts; accumulated
    // evidence work unknown (single recorded_at, no duration).
    let evidence = &cost["evidence"];
    assert_eq!(evidence["status"], json!("present"));
    assert_eq!(evidence["supportCount"], json!(2));
    assert_eq!(evidence["accumulatedSeconds"]["status"], json!("unknown"));
    assert!(evidence["accumulatedSeconds"].get("seconds").is_none());
    // Operation journal: declared non-source, unknown times.
    assert_eq!(cost["operationJournal"]["status"], json!("unknown"));
    assert_eq!(
        cost["operationJournal"]["wallClockSeconds"]["status"],
        json!("unknown")
    );
    assert_eq!(view["coverage"]["operationalCostStatus"], json!("present"));

    // Plain rendering carries the same declarations in words.
    let plain = run(
        &root,
        &[
            "dossier",
            "TASK-1",
            "--request",
            "exec-cost-a",
            "--request",
            "exec-cost-b",
            "--now",
            "1900002000",
        ],
    );
    assert!(plain.status.success(), "{}", stderr(&plain));
    let text = stdout(&plain);
    assert!(
        text.contains("Operational cost"),
        "plain lacks cost section:\n{text}"
    );
    assert!(
        text.contains("wall-clock=1100s"),
        "plain wall-clock: {text}"
    );
    assert!(
        text.contains("unknown (execution receipts record"),
        "plain unknown: {text}"
    );
}

#[test]
fn cli_dossier_declares_unknown_cost_without_inventing_zero() {
    // AC1 negative: a task with no executions and no evidence
    // records. Stores were read (absent), but every time metric
    // is unknown with cause — the JSON carries no seconds value
    // at all for them, never a borrowed zero.
    let root = unique_project("unknown");
    write_task(&root);

    let output = run(
        &root,
        &["dossier", "TASK-1", "--json", "--now", "1900002000"],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let view = parse_json(&output);
    let cost = &view["operationalCost"];
    assert_eq!(cost["createsCostLedger"], json!(false));

    let executions = &cost["executions"];
    assert_eq!(executions["status"], json!("absent"));
    assert_eq!(executions["executionCount"], json!(0));
    for metric in ["wallClockSeconds", "recordedDurationSeconds"] {
        assert_eq!(executions[metric]["status"], json!("unknown"), "{metric}");
        assert!(
            executions[metric].get("seconds").is_none(),
            "{metric} invented a value"
        );
        assert!(
            executions[metric]["cause"]
                .as_str()
                .is_some_and(|c| !c.is_empty()),
            "{metric} lacks cause"
        );
    }
    for sum in ["waitingSeconds", "accumulatedObservedSeconds"] {
        assert_eq!(
            executions[sum]["metric"]["status"],
            json!("unknown"),
            "{sum}"
        );
        assert!(
            executions[sum]["metric"].get("seconds").is_none(),
            "{sum} invented"
        );
        assert_eq!(executions[sum]["included"], json!(0));
        assert_eq!(executions[sum]["excluded"], json!(0));
    }

    let evidence = &cost["evidence"];
    assert_eq!(evidence["status"], json!("absent"));
    assert_eq!(evidence["supportCount"], json!(0));
    assert_eq!(evidence["wallClockSeconds"]["status"], json!("unknown"));
    assert!(evidence["wallClockSeconds"].get("seconds").is_none());
    assert_eq!(evidence["accumulatedSeconds"]["status"], json!("unknown"));

    assert_eq!(cost["operationJournal"]["status"], json!("unknown"));
    assert!(cost["operationJournal"]["cause"]
        .as_str()
        .is_some_and(|cause| cause.contains("no instants")));
    assert_eq!(cost["workExperience"]["status"], json!("absent"));
    assert_eq!(
        cost["workExperience"]["heldSeconds"]["status"],
        json!("unknown")
    );
    assert!(cost["workExperience"]["heldSeconds"]
        .get("seconds")
        .is_none());

    assert_eq!(cost["wallClockSeconds"]["status"], json!("unknown"));
    assert!(cost["wallClockSeconds"].get("seconds").is_none());
}

#[test]
fn dossier_read_creates_no_cost_ledger() {
    // AC4: reading the dossier twice changes no backlog byte
    // and creates no cost file anywhere under the project; the
    // projection declares createsCostLedger=false. (Opening the
    // pre-existing local execution journal may create its
    // operational-state database beside the project — that
    // predates this projection and holds no cost data; the
    // backlog snapshot plus the cost-name walk pin the claim
    // this task makes: no NEW cost persistence.)
    let root = unique_project("ledger");
    write_task(&root);
    issue_and_deliver(&root, "exec-cost-a", "1900000000", "1900000120");
    let before = snapshot_backlog(&root);
    let cost_files_before: std::collections::BTreeSet<String> =
        cost_files_under(&root).into_iter().collect();

    let first = dossier_json(&root, "1900002000");
    let second = dossier_json(&root, "1900002000");
    assert_eq!(first["operationalCost"], second["operationalCost"]);
    assert_eq!(first["operationalCost"]["createsCostLedger"], json!(false));
    assert_eq!(
        snapshot_backlog(&root),
        before,
        "dossier read mutated backlog bytes"
    );
    // No NEW cost-named file appears either (the fixture task
    // file itself legitimately contains "Cost" in its name).
    let after_files: std::collections::BTreeSet<String> =
        cost_files_under(&root).into_iter().collect();
    assert_eq!(
        after_files, cost_files_before,
        "cost-named files changed on read"
    );
    let created: Vec<&String> = after_files.difference(&cost_files_before).collect();
    assert!(
        created.is_empty(),
        "a cost ledger file appeared: {created:?}"
    );
}

#[tokio::test]
async fn not_visible_execution_source_never_reaches_cost_projection() {
    // AC3 at the adapter seam the hosted gate uses: the same
    // authorized parts assembled with the execution journal
    // declared NotVisible project no request id, receipt id or
    // instant from that source into operationalCost — only the
    // not-visible declaration. The Visible assembly of the
    // identical parts proves the data really was there.
    let root = unique_project("withheld");
    write_task(&root);
    issue_and_deliver(&root, "exec-cost-a", "1900000000", "1900000120");

    let project = hodei_boards_backlog::project::ProjectContext::open(&root).expect("open project");
    let tasks = hodei_boards_backlog::task::load_all_tasks(&project).expect("load tasks");
    let task = &tasks[0];
    let (executions, executions_known, missing) = task_dossier::collect_executions(
        &project,
        task,
        &["exec-cost-a".to_string()],
        1_900_002_000,
    )
    .await;
    assert!(executions_known);
    assert_eq!(missing, 0);
    assert_eq!(executions.len(), 1);
    let (all_decisions, decisions_known) = task_dossier::decisions_with_known(&project);
    let questions = task_dossier::question_inputs(task, &all_decisions);
    let decisions = task_dossier::decision_inputs(task, &all_decisions);
    let (evidence, evidence_known) = task_dossier::evidence_for(&project, task);
    let (claim, claim_known) = task_dossier::claim_for(&project, task);

    let assemble = |cost_access: CostAccessInput| {
        task_dossier::assemble_dossier(task_dossier::DossierParts {
            task: task_dossier::task_input(&project, task),
            capsule: None,
            evidence: evidence.clone(),
            evidence_known,
            executions: executions.clone(),
            executions_known,
            missing_request_count: missing,
            claim: claim.clone(),
            claim_known,
            questions: questions.clone(),
            decisions: decisions.clone(),
            decisions_known,
            external_findings: Vec::new(),
            external_findings_known: false,
            cost_access,
            may_request: true,
            adapter_offers_delivery: true,
            now_unix: 1_900_002_000,
        })
    };

    let visible = assemble(CostAccessInput::default());
    assert_eq!(visible.operational_cost.executions.status, "present");
    assert_eq!(visible.operational_cost.executions.entries.len(), 1);
    assert_eq!(
        visible.operational_cost.executions.entries[0].request_id,
        "exec-cost-a"
    );

    let withheld = assemble(CostAccessInput {
        executions: CostSourceAccess::NotVisible,
        ..CostAccessInput::default()
    });
    assert_eq!(withheld.operational_cost.executions.status, "not-visible");
    assert_eq!(withheld.operational_cost.executions.execution_count, None);
    assert!(withheld.operational_cost.executions.entries.is_empty());
    let encoded =
        serde_json::to_string(&withheld.operational_cost.executions).expect("encode cost");
    assert!(
        !encoded.contains("exec-cost-a"),
        "withheld request leaked: {encoded}"
    );
    assert!(
        !encoded.contains("receipt"),
        "withheld receipt leaked: {encoded}"
    );
    assert_eq!(
        withheld.operational_cost.wall_clock_seconds.status, "unknown",
        "union wall-clock must not be derived from a withheld source"
    );
}

async fn api_call(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:6420")
        .header("content-type", "application/json");
    let payload = body
        .map(|value| Body::from(value.to_string()))
        .unwrap_or_else(Body::empty);
    let response = app
        .oneshot(builder.body(payload).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn cli_and_api_share_operational_cost_projection() {
    // Surface declaration: the cost projection lives in the
    // shared pure dossier model, so it appears verbatim on the
    // two existing dossier surfaces — CLI `dossier` and local
    // API GET /api/work/tasks/{id}/dossier. There is no MCP
    // dossier tool in this base and none is invented here
    // (the 45-tool MCP contract is untouched); My Work does
    // not load execution/evidence planes per item, so it
    // declares no cost rather than deriving one from claims.
    let root = unique_project("parity");
    write_task(&root);
    issue_and_deliver(&root, "exec-cost-a", "1900000000", "1900000120");
    issue_and_deliver(&root, "exec-cost-b", "1900001000", "1900001100");

    let cli_view = dossier_json(&root, "1900002000");

    let project = hodei_boards_backlog::project::ProjectContext::open(&root).expect("open project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let app = local_router(state);
    let (status, api_view) = api_call(
        app,
        "GET",
        "/api/work/tasks/TASK-1/dossier?request=exec-cost-a,exec-cost-b",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{api_view}");

    assert_eq!(
        api_view["operationalCost"], cli_view["operationalCost"],
        "CLI/API operational cost diverges"
    );
    assert_eq!(
        api_view["coverage"]["operationalCostStatus"],
        cli_view["coverage"]["operationalCostStatus"]
    );
    assert_eq!(
        cli_view["operationalCost"]["executions"]["status"],
        json!("present")
    );
}
