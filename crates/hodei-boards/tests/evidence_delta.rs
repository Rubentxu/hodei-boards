//! HDB-47 (Agent Skills A05) delta-validation journeys over the
//! evidence and execution receipts Boards already produces
//! (HDB-31 evidence, HDB-35 execution, inside the
//! delivery-first-testing contract): every verdict stays
//! distinguishable, a relevant revision change stales only the
//! affected binding, still-current evidence is reused verbatim
//! while only the pending guarantee runs fresh, permissions and
//! destination are rechecked when the evidence is used, and a
//! PASS receipt by itself neither closes the task nor grants
//! authority. No new evidence system: only the existing CLI
//! surfaces (`task evidence`, `task execution`) are driven.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb47-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Delta Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn task_path(root: &Path) -> PathBuf {
    root.join("backlog/tasks/task-1 - Delta Work.md")
}

fn write_task(root: &Path, status: &str, criteria: &[&str]) -> PathBuf {
    let lines: Vec<String> = criteria
        .iter()
        .enumerate()
        .map(|(index, text)| format!("- [ ] #{} {text}", index + 1))
        .collect();
    let content = format!(
        "---\nid: TASK-1\ntitle: Delta Work\nstatus: {status}\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n{}\n<!-- AC:END -->\n",
        lines.join("\n")
    );
    let path = task_path(root);
    fs::write(&path, content).expect("write task");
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

fn run_ok(project: &Path, args: &[&str]) -> Value {
    let output = run(project, args);
    assert_eq!(
        output.status.code(),
        Some(0),
        "args {args:?} stdout: {} stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "invalid JSON ({error}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn evidence_list(root: &Path) -> Value {
    run_ok(root, &["task", "evidence", "list", "TASK-1", "--json"])
}

fn supports_of(group: &Value) -> Vec<Value> {
    group["supports"]
        .as_array()
        .map_or_else(Vec::new, |supports| supports.to_vec())
}

fn state_of(support: &Value) -> Value {
    support["derivedState"].clone()
}

fn group_by_hash<'a>(groups: &'a [Value], hash: &str) -> &'a Value {
    groups
        .iter()
        .find(|group| group["criterionHash"] == json!(hash))
        .unwrap_or_else(|| panic!("group {hash} in {groups:?}"))
}

/// AC1 + AC2 + delta reuse: PASS/FAIL/BLOCKED/NOT_RUN stay
/// distinguishable, editing one criterion stales only its own
/// binding, the untouched verified/blocked/not-run records are
/// reused verbatim (same ids, producers and provenance), and
/// only the staled criterion runs fresh.
#[test]
fn verdicts_stay_distinct_stale_stales_and_delta_runs_only_pending() {
    let root = unique_project("delta");
    let criteria = [
        "Delta criterion one holds",
        "Delta criterion two renders",
        "Delta criterion three persists",
        "Delta criterion four loads",
    ];
    let path = write_task(&root, "To Do", &criteria);

    // One real outcome per verdict class, each with its own
    // producer so provenance stays attributable after any reuse.
    let pass = run_ok(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "1",
            "--producer",
            "producer-pass",
            "--method",
            "cmd:true",
            "--run",
            "true",
            "--json",
        ],
    );
    let fail = run_ok(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "producer-fail",
            "--method",
            "cmd:false",
            "--run",
            "false",
            "--json",
        ],
    );
    let blocked = run_ok(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "3",
            "--producer",
            "producer-blocked",
            "--method",
            "manual",
            "--result",
            "blocked",
            "--json",
        ],
    );
    let not_run = run_ok(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "4",
            "--producer",
            "producer-not-run",
            "--method",
            "manual",
            "--result",
            "not-run",
            "--json",
        ],
    );
    assert_eq!(pass["result"], json!("pass"));
    assert_eq!(pass["exitCode"], json!(0));
    assert_eq!(fail["result"], json!("fail"));
    assert_eq!(fail["exitCode"], json!(1));

    // An acceptance decision over the verified PASS, without any
    // canonical receipt, is only ever recorded-pending (AC4 side
    // of the evidence contract; the receipt side is below).
    let accepted = run(
        &root,
        &[
            "task",
            "evidence",
            "accept",
            "TASK-1",
            "--criterion",
            "1",
            "--accept-by",
            "alice",
            "--method",
            "review",
            "--target-status",
            "Done",
            "--support",
            pass["id"].as_str().expect("pass id"),
        ],
    );
    assert_eq!(accepted.status.code(), Some(0));

    let report = evidence_list(&root);
    assert_eq!(report["taskStatus"], json!("To Do"));
    let revision_before = report["taskRevision"]
        .as_str()
        .expect("task revision")
        .to_string();
    let expected = [
        ("verified", true, "producer-pass"),
        ("failed", false, "producer-fail"),
        ("blocked", false, "producer-blocked"),
        ("not-run", false, "producer-not-run"),
    ];
    for (index, (state, fulfilled, producer)) in expected.iter().enumerate() {
        let group = &report["criteria"][index];
        assert_eq!(
            group["fulfilledByVerifiedSupport"],
            json!(*fulfilled),
            "{group}"
        );
        let supports = supports_of(group);
        assert_eq!(supports.len(), 1, "{group}");
        assert_eq!(state_of(&supports[0]), json!(*state), "{group}");
        assert_eq!(supports[0]["record"]["producer"], json!(*producer));
    }
    assert_eq!(
        report["criteria"][0]["acceptances"][0]["confirmation"],
        json!("recorded-pending")
    );

    // Relevant revision change: criterion two gains one character.
    // Its binding stales; every other binding must survive as-is.
    let edited = [
        criteria[0],
        "Delta criterion two renders!",
        criteria[2],
        criteria[3],
    ];
    write_task(&root, "To Do", &edited);
    let bytes_after_edit = fs::read(&path).expect("task bytes after edit");

    let report = evidence_list(&root);
    assert_ne!(
        report["taskRevision"].as_str(),
        Some(revision_before.as_str()),
        "the observed task revision moved"
    );
    // Reused vigente: same record, same producer, same provenance
    // revision -- no re-execution was needed or performed.
    let reused = supports_of(&report["criteria"][0]);
    assert_eq!(reused.len(), 1);
    assert_eq!(reused[0]["record"]["id"], pass["id"]);
    assert_eq!(reused[0]["record"]["producer"], json!("producer-pass"));
    assert_eq!(
        reused[0]["record"]["taskRevision"].as_str(),
        Some(revision_before.as_str())
    );
    assert_eq!(state_of(&reused[0]), json!("verified"));
    assert_eq!(
        report["criteria"][0]["fulfilledByVerifiedSupport"],
        json!(true)
    );
    assert_eq!(
        supports_of(&report["criteria"][2])[0]["record"]["id"],
        blocked["id"]
    );
    assert_eq!(
        state_of(&supports_of(&report["criteria"][2])[0]),
        json!("blocked")
    );
    assert_eq!(
        supports_of(&report["criteria"][3])[0]["record"]["id"],
        not_run["id"]
    );
    assert_eq!(
        state_of(&supports_of(&report["criteria"][3])[0]),
        json!("not-run")
    );
    // Pending after the edit: the new text accredits nothing yet.
    let pending = &report["criteria"][1];
    assert_eq!(pending["fulfilledByVerifiedSupport"], json!(false));
    assert!(supports_of(pending).is_empty(), "{pending}");
    // The old PASS/FAIL binding is preserved as stale history,
    // with its producer intact, never reassigned to the new text.
    let historical = group_by_hash(
        report["historical"].as_array().expect("historical"),
        fail["criterionHash"].as_str().expect("fail hash"),
    );
    assert_eq!(historical["fulfilledByVerifiedSupport"], json!(false));
    assert_eq!(historical["supports"][0]["record"]["id"], fail["id"]);
    assert_eq!(
        historical["supports"][0]["record"]["producer"],
        json!("producer-fail")
    );
    assert_eq!(state_of(&historical["supports"][0]), json!("stale"));
    // Nothing ran on its own: still exactly the four records made.
    let current_total: usize = report["criteria"]
        .as_array()
        .expect("criteria")
        .iter()
        .map(|group| supports_of(group).len())
        .sum();
    let historical_total: usize = report["historical"]
        .as_array()
        .expect("historical")
        .iter()
        .map(|group| supports_of(group).len())
        .sum();
    assert_eq!(current_total + historical_total, 4);

    // Fresh execution runs only for the pending (staled) criterion.
    let fresh = run_ok(
        &root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "producer-fresh",
            "--method",
            "cmd:true-fresh",
            "--run",
            "true",
            "--json",
        ],
    );
    assert_ne!(fresh["id"], fail["id"]);
    let report = evidence_list(&root);
    let renewed = supports_of(&report["criteria"][1]);
    assert_eq!(renewed.len(), 1);
    assert_eq!(renewed[0]["record"]["id"], fresh["id"]);
    assert_eq!(renewed[0]["record"]["producer"], json!("producer-fresh"));
    assert_eq!(state_of(&renewed[0]), json!("verified"));
    assert_eq!(
        report["criteria"][1]["fulfilledByVerifiedSupport"],
        json!(true)
    );
    // The reused criterion was not re-run or replaced by the delta.
    let reused = supports_of(&report["criteria"][0]);
    assert_eq!(reused.len(), 1);
    assert_eq!(reused[0]["record"]["id"], pass["id"]);
    // History remains history after the fresh run.
    let historical = group_by_hash(
        report["historical"].as_array().expect("historical"),
        fail["criterionHash"].as_str().expect("fail hash"),
    );
    assert_eq!(state_of(&historical["supports"][0]), json!("stale"));

    // Evidence writes never touched the edited task file.
    assert_eq!(
        fs::read(&path).expect("task bytes at end"),
        bytes_after_edit
    );
    assert_eq!(report["taskStatus"], json!("To Do"));
    let _ = fs::remove_dir_all(&root);
}

/// AC3 + AC4 on the receipt side: a current PASS result receipt
/// accredits no criterion and closes nothing by itself; the
/// destination route is rechecked when the evidence is used
/// (same deterministic binding over another route conflicts,
/// a factory-route delivery to the reference harness is
/// rejected), and forged tenant/actor receipts answer with the
/// value-free binding/actor codes (exercised by the demo).
#[test]
fn receipt_pass_neither_closes_nor_grants_and_destination_is_rechecked() {
    let root = unique_project("receipt");
    let path = write_task(&root, "To Do", &["Receipt criterion associates only"]);
    let before = fs::read(&path).expect("task bytes");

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
            "exec-delta-1",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    let delivered = run_ok(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            "exec-delta-1",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(delivered["projection"]["state"], json!("admitted"));
    assert_eq!(
        delivered["projection"]["currentResult"]["result"],
        json!("pass")
    );

    // The PASS receipt alone accredits nothing: no support record
    // appeared and the criterion is not fulfilled by it (AC4).
    let report = evidence_list(&root);
    assert!(supports_of(&report["criteria"][0]).is_empty());
    assert_eq!(
        report["criteria"][0]["fulfilledByVerifiedSupport"],
        json!(false)
    );
    assert_eq!(report["taskStatus"], json!("To Do"));
    assert_eq!(fs::read(&path).expect("task bytes after receipt"), before);

    // Destination rechecked at use: the same deterministic
    // binding (same identity seed) issued over the factory route
    // conflicts fail-closed instead of silently re-routing.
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
            "--now",
            "1900000000",
            "--json",
        ],
    );
    let rerouted = run(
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
            "--route",
            "factory",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(rerouted.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&rerouted.stderr).contains("already exists with different content"),
        "stderr: {}",
        String::from_utf8_lossy(&rerouted.stderr)
    );

    // A factory-route request delivered to the reference harness
    // is refused on the receipt itself: rejected state, no
    // current result, explicit reason, nothing accredited.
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
            "--route",
            "factory",
            "--request-id",
            "exec-delta-factory",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    let factory = run_ok(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            "exec-delta-factory",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(factory["projection"]["state"], json!("rejected"));
    assert_eq!(factory["projection"]["currentResult"], Value::Null);
    assert_eq!(
        factory["projection"]["receipts"][0]["receipt"]["reason"],
        json!("route-not-served-by-reference-harness")
    );

    // Permissions rechecked at use: forged cross-tenant and
    // cross-actor receipts are rejected with value-free codes.
    let demo = run_ok(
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
    assert_eq!(demo["ok"], json!(true), "{demo}");
    assert_eq!(demo["crossTenantCode"], json!("binding-mismatch"));
    assert_eq!(demo["crossActorCode"], json!("actor-mismatch"));
    assert_eq!(demo["staleCurrentResult"], Value::Null);

    // After every receipt above the task is still open and its
    // canonical bytes are untouched (AC4).
    assert_eq!(fs::read(&path).expect("task bytes at end"), before);
    assert_eq!(evidence_list(&root)["taskStatus"], json!("To Do"));
    let _ = fs::remove_dir_all(&root);
}

/// AC2 on the receipt side + delta: after a relevant revision
/// change the previously current PASS receipt is historical and
/// associates with nothing; a fresh request for the new text is
/// the only new execution and associates as current.
#[test]
fn moved_revision_makes_receipt_historical_and_only_the_new_text_runs_fresh() {
    let root = unique_project("stale-receipt");
    let path = write_task(&root, "To Do", &["Stale receipt criterion holds"]);
    let before = fs::read(&path).expect("task bytes");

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
            "exec-delta-stale",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    let delivered = run_ok(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            "exec-delta-stale",
            "--actor",
            "alice",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(
        delivered["projection"]["currentResult"]["result"],
        json!("pass")
    );
    assert_eq!(fs::read(&path).expect("after deliver"), before);

    // One-character criterion edit: same request, same stored
    // receipts, but now historical only.
    write_task(&root, "To Do", &["Stale receipt criterion holds!"]);
    let after_edit = fs::read(&path).expect("task bytes after edit");
    let stale = run_ok(
        &root,
        &[
            "task",
            "execution",
            "state",
            "TASK-1",
            "--request",
            "exec-delta-stale",
            "--json",
        ],
    );
    assert_eq!(stale["currentResult"], Value::Null);
    let verdicts: Vec<Value> = stale["receipts"]
        .as_array()
        .expect("receipts")
        .iter()
        .map(|receipt| receipt["verdict"].clone())
        .collect();
    assert!(
        verdicts
            .iter()
            .all(|verdict| *verdict == json!("historical")),
        "{verdicts:?}"
    );
    // The read-only state projection wrote nothing.
    assert_eq!(fs::read(&path).expect("after state"), after_edit);

    // Delta: only the new text gets a fresh request + delivery,
    // and only that receipt associates as current.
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
            "exec-delta-fresh",
            "--now",
            "1900000100",
            "--json",
        ],
    );
    let fresh = run_ok(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            "exec-delta-fresh",
            "--actor",
            "alice",
            "--now",
            "1900000100",
            "--json",
        ],
    );
    assert_eq!(
        fresh["projection"]["currentResult"]["result"],
        json!("pass")
    );
    assert!(fresh["projection"]["receipts"]
        .as_array()
        .expect("receipts")
        .iter()
        .all(|receipt| receipt["verdict"] == json!("current")));
    // The stale request still associates with nothing current.
    let stale = run_ok(
        &root,
        &[
            "task",
            "execution",
            "state",
            "TASK-1",
            "--request",
            "exec-delta-stale",
            "--json",
        ],
    );
    assert_eq!(stale["currentResult"], Value::Null);
    assert_eq!(fs::read(&path).expect("task bytes at end"), after_edit);
    let _ = fs::remove_dir_all(&root);
}

// ---- Receipt-side verdicts at the service boundary (AC1/AC3) ----
//
// The reference harness only ever reports `pass`; external
// consumers report their own outcome. Boards must keep every
// producer outcome distinguishable on the receipt itself and
// must never let one outcome borrow another's meaning: the
// projection carries the result verbatim, and only `pass` may
// ever fulfill through the evidence rules (test 1 above).

use std::sync::Arc;

use hodei_boards::task_execution::ExecutionService;
use hodei_boards_core::extension::TaskIdentity;
use hodei_boards_core::{
    context_hrn, criterion_identity, CriterionBinding, CurrentBinding, DelegationGrant,
    ExecutionLimits, ExecutionReceipt, ExecutionRequest, ExecutionResult, ExecutionRoute,
    ReferenceExecutor, VerifiedPrincipal, EXECUTION_ACTION, EXECUTION_RECEIPT_SCHEMA_VERSION,
    EXECUTION_SCHEMA_VERSION, PRINCIPAL_SERVICE_ACCOUNT, PRINCIPAL_USER, PROVIDER_HOSTED_SQL,
};
use hodei_boards_store::{OperationStore, SqliteOperationStore};

const NOW: i64 = 1_900_000_000;
const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn delta_requester() -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: "hrn:hodei:iam:global:acme:User/alice".to_string(),
        kind: PRINCIPAL_USER.to_string(),
        account: Some("acme".to_string()),
    }
}

fn delta_effective() -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: "hrn:hodei:iam:global:acme:ServiceAccount/runner".to_string(),
        kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
        account: Some("acme".to_string()),
    }
}

fn delta_delegation() -> DelegationGrant {
    DelegationGrant {
        grant_id: "grant-delta".to_string(),
        executor_subject: delta_effective().subject.clone(),
        executor_kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
        executor_account: Some("acme".to_string()),
        delegator_subject: delta_requester().subject.clone(),
        delegator_kind: PRINCIPAL_USER.to_string(),
        delegator_account: Some("acme".to_string()),
        account: "acme".to_string(),
        actions: vec![EXECUTION_ACTION.to_string()],
        resources: vec!["HDB-47".to_string()],
        expires_at_unix: NOW + 3600,
    }
}

fn delta_sample_request(id: &str) -> ExecutionRequest {
    let text = "Delta receipt criterion holds";
    ExecutionRequest {
        schema_version: EXECUTION_SCHEMA_VERSION.to_string(),
        request_id: id.to_string(),
        provider: PROVIDER_HOSTED_SQL.to_string(),
        identity: TaskIdentity {
            account: "acme".to_string(),
            source_id: "home-repo".to_string(),
            task_id: "HDB-47".to_string(),
            incarnation: Some("inc-1".to_string()),
        },
        task_revision: REVISION.to_string(),
        criterion: CriterionBinding {
            criterion_hash: criterion_identity(text),
            criterion_text: text.to_string(),
            criterion_index: Some(1),
        },
        requester: delta_requester(),
        effective_actor: delta_effective(),
        delegation: Some(delta_delegation()),
        route: ExecutionRoute::ReferenceHarness,
        destination: "reference-harness".to_string(),
        limits: ExecutionLimits {
            max_deliveries: 5,
            deadline_unix: NOW + 3600,
        },
        work_order_ref: None,
        context_capsule_id: None,
        issued_at_unix: NOW,
    }
}

fn delta_service() -> ExecutionService {
    let store = Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let source = context_hrn("acme", "BacklogSource", "home-repo").expect("source hrn");
    ExecutionService::new(store as Arc<dyn OperationStore>, source).expect("service")
}

/// AC1 (receipt side) + AC3 (permission at use time): each
/// producer outcome -- pass, fail, blocked, not-run -- is kept
/// verbatim and distinguishable in the projection, only pass
/// may fulfill, and the same stored receipts stop associating
/// the moment the authority judgement behind the delegation no
/// longer holds.
/// Hallucinated-result receipts below stand for external
/// consumers: the harness mints only `pass`, so the outcome
/// field of its genuine result receipt is replaced before
/// ingest to simulate each other producer verdict.
#[tokio::test]
async fn receipt_outcomes_stay_distinct_and_authority_is_rechecked_at_use() {
    let service = delta_service();
    let mut seen = Vec::new();
    for (id, outcome) in [
        ("exec-delta-pass", ExecutionResult::Pass),
        ("exec-delta-fail", ExecutionResult::Fail),
        ("exec-delta-blocked", ExecutionResult::Blocked),
        ("exec-delta-not-run", ExecutionResult::NotRun),
    ] {
        let request = delta_sample_request(id);
        service.issue(&request, true, NOW).await.expect("issue");
        let current = CurrentBinding::new(
            REVISION,
            Some("inc-1".to_string()),
            vec![request.criterion.criterion_hash.clone()],
        );
        let mut harness = ReferenceExecutor::new();
        let minted = harness.consume(&request, true, 1, NOW);
        let mut result_receipt: ExecutionReceipt = minted[1].clone();
        result_receipt.result = Some(outcome);
        result_receipt.receipt_id = format!("{}:external-{outcome:?}", result_receipt.receipt_id);
        assert_eq!(
            result_receipt.schema_version,
            EXECUTION_RECEIPT_SCHEMA_VERSION
        );
        service
            .ingest_receipt(id, &result_receipt, &current, true, NOW)
            .await
            .expect("ingest producer outcome");
        let projection = service
            .projection(id, &current, true, NOW)
            .await
            .expect("projection");
        let current_result = projection.current_result.expect("current result");
        assert_eq!(current_result.result, Some(outcome), "{id}");
        assert_eq!(outcome.may_fulfill(), outcome == ExecutionResult::Pass);
        seen.push(outcome.as_str());
        // Authority rechecked at use: without the delegator
        // judgement the very same stored receipt no longer
        // associates -- unverifiable, never current.
        let revoked = service
            .projection(id, &current, false, NOW)
            .await
            .expect("projection without delegator authority");
        assert!(revoked.current_result.is_none(), "{id}");
        assert!(
            revoked
                .receipts
                .iter()
                .all(|receipt| receipt.verdict == "unverifiable"),
            "{id}"
        );
    }
    assert_eq!(seen, ["pass", "fail", "blocked", "not-run"]);
}
