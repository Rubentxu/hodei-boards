//! HDB-42 (UX-04) integration: the dossier keeps native state,
//! observed execution/coordination and evidence/acceptance apart
//! with source and revision each; an external Done stays visible
//! without an invented acceptance; renumbering keeps fulfillment
//! while editing moves evidence to history without accrediting
//! the new text; an unknown result blocks blind retry until
//! reconciliation; controls appear only when the INT-01
//! reference adapter offers them; handoff conserves candidates
//! and checkpoint without a new claim or re-execution; and the
//! API answers the same authorized view as the CLI with uniform
//! absence across scopes.

use std::collections::BTreeSet;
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
use hodei_boards::task_execution::{current_binding, ExecutionService};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::{FocusList, ReferenceExecutor};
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
        "hodei-boards-hdb42-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Dossier Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .expect("write config");
    root
}

fn task_path(root: &Path) -> PathBuf {
    root.join("backlog/tasks/task-1 - Dossier Work.md")
}

fn write_task(root: &Path, status: &str, criteria: &[&str]) -> PathBuf {
    let lines: Vec<String> = criteria
        .iter()
        .enumerate()
        .map(|(index, text)| format!("- [ ] #{} {text}", index + 1))
        .collect();
    let content = format!(
        "---\nid: TASK-1\ntitle: Dossier Work\nstatus: {status}\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n{}\n<!-- AC:END -->\n",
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

fn dossier(root: &Path, extra: &[&str]) -> Value {
    let mut args = vec!["dossier", "TASK-1", "--json"];
    args.extend_from_slice(extra);
    run_json(root, &args)
}

fn add_verified(root: &Path, criterion: &str) -> Value {
    run_json(
        root,
        &[
            "task",
            "evidence",
            "add",
            "TASK-1",
            "--criterion",
            criterion,
            "--producer",
            "runner",
            "--method",
            "cmd:true",
            "--run",
            "true",
            "--json",
        ],
    )
}

fn control<'a>(view: &'a Value, id: &str) -> &'a Value {
    view["controls"]
        .as_array()
        .expect("controls")
        .iter()
        .find(|entry| entry["id"] == json!(id))
        .unwrap_or_else(|| panic!("control {id} missing in {view}"))
}

fn intervention_codes(view: &Value) -> Vec<String> {
    view["interventions"]
        .as_array()
        .expect("interventions")
        .iter()
        .map(|entry| {
            format!(
                "{}:{}",
                entry["kind"].as_str().unwrap_or("?"),
                entry["causeCode"].as_str().unwrap_or("?")
            )
        })
        .collect()
}

fn strip_clock_fields(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("issuedAt");
            map.remove("checkpointIssuedAt");
            for child in map.values_mut() {
                strip_clock_fields(child);
            }
        }
        Value::Array(items) => {
            for child in items {
                strip_clock_fields(child);
            }
        }
        _ => {}
    }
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

#[test]
fn planes_distinguish_native_observed_evidence_and_capsule_verbatim() {
    let root = unique_project("planes");
    let path = write_task(
        &root,
        "To Do",
        &["First criterion holds", "Second criterion renders"],
    );
    let before = fs::read_to_string(&path).expect("task before");
    let support = add_verified(&root, "2");
    let support_id = support["id"].as_str().expect("support id").to_string();

    let issued = run_json(
        &root,
        &[
            "task",
            "execution",
            "request",
            "TASK-1",
            "--criterion",
            "2",
            "--actor",
            "alice",
            "--request-id",
            "exec-planes",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    assert_eq!(issued["request"]["requestId"], json!("exec-planes"));

    let view = dossier(&root, &["--request", "exec-planes", "--now", "1900000100"]);
    // Plane (a): native as written, with revision.
    assert_eq!(view["native"]["status"], json!("To Do"));
    assert_eq!(view["native"]["statusClass"], json!("pending"));
    assert!(view["native"]["source"]["fileRevision"]
        .as_str()
        .is_some_and(|revision| revision.len() == 64));
    assert_eq!(view["native"]["criteria"][1]["index"], json!(2));
    // Plane (b): solicitud registrada, not yet acknowledged.
    let execution = &view["observed"]["executions"][0];
    assert_eq!(execution["requestId"], json!("exec-planes"));
    assert_eq!(execution["phase"], json!("registered"));
    assert_eq!(execution["route"], json!("reference-harness"));
    assert_eq!(execution["requesterSubject"], json!("alice"));
    assert_eq!(execution["receipts"], json!([]));
    // Plane (c): shared AG-03 report, verified support on #2 only.
    assert_eq!(
        view["evidence"]["criteria"][1]["fulfilledByVerifiedSupport"],
        json!(true)
    );
    assert_eq!(
        view["criteria"][1]["supportCandidate"]["recordId"],
        json!(support_id)
    );
    assert_eq!(
        view["criteria"][1]["supportCandidate"]["derivedState"],
        json!("verified")
    );
    assert_eq!(view["criteria"][0]["gaps"][0]["code"], json!("missing"));
    // Chronology projects every material source in order.
    let kinds: Vec<&str> = view["chronology"]
        .as_array()
        .expect("chronology")
        .iter()
        .map(|entry| entry["kind"].as_str().unwrap_or("?"))
        .collect();
    let evidence_pos = kinds
        .iter()
        .position(|kind| *kind == "evidence-record")
        .expect("evidence entry");
    let request_pos = kinds
        .iter()
        .position(|kind| *kind == "execution-request")
        .expect("request entry");
    assert!(evidence_pos < request_pos, "chronology order: {kinds:?}");
    assert!(view["chronology"]
        .as_array()
        .expect("chronology")
        .iter()
        .all(|entry| !entry["source"].as_str().unwrap_or("").is_empty()));
    // Capsule verbatim: same identity/manifest as the context CLI.
    let capsule = run_json(&root, &["context", "TASK-1", "--json"]);
    assert_eq!(
        view["capsule"]["capsuleId"], capsule["capsuleId"],
        "dossier capsule must be the shared capsule"
    );
    assert_eq!(
        view["capsule"]["manifest"], capsule["manifest"],
        "capsule manifest must match verbatim"
    );
    assert_eq!(view["handoff"]["pendingRequestIds"], json!(["exec-planes"]));
    assert_eq!(view["handoff"]["createsReservation"], json!(false));
    assert_eq!(view["handoff"]["reexecutesWork"], json!(false));
    // Reading wrote no task byte.
    assert_eq!(fs::read_to_string(&path).expect("task after"), before);
}

#[test]
fn external_done_visible_without_acceptance_or_reopen() {
    let root = unique_project("done");
    let path = write_task(&root, "Done", &["Criterion holds"]);
    let before = fs::read_to_string(&path).expect("task before");
    let support = add_verified(&root, "1");
    let support_id = support["id"].as_str().expect("support id").to_string();
    assert!(support["id"].as_str().is_some());

    let view = dossier(&root, &[]);
    assert_eq!(view["native"]["status"], json!("Done"));
    assert_eq!(view["native"]["statusClass"], json!("completed"));
    assert_eq!(view["evidence"]["taskStatus"], json!("Done"));
    assert_eq!(
        view["evidence"]["criteria"][0]["fulfilledByVerifiedSupport"],
        json!(true)
    );
    assert!(view["evidence"]["criteria"][0]
        .get("acceptances")
        .is_none_or(|acceptances| acceptances == &json!([])));
    assert!(
        intervention_codes(&view)
            .iter()
            .all(|code| !code.contains("accept")),
        "no approval intervention may be invented: {:?}",
        intervention_codes(&view)
    );
    assert_eq!(fs::read_to_string(&path).expect("task after"), before);

    // A recorded acceptance presents as observed-external (the
    // shared AG-03 derivation): visible, still no invented receipt.
    let accepted = run_json(
        &root,
        &[
            "task",
            "evidence",
            "accept",
            "TASK-1",
            "--criterion",
            "1",
            "--accept-by",
            "carol",
            "--target-status",
            "Done",
            "--support",
            &support_id,
            "--json",
        ],
    );
    assert_eq!(accepted["kind"], json!("acceptance"));
    assert!(accepted
        .get("canonicalReceipt")
        .is_none_or(|value| value.is_null()));
    let view = dossier(&root, &[]);
    assert_eq!(view["native"]["status"], json!("Done"));
    let review = &view["criteria"][0]["reviewDecisions"][0];
    assert_eq!(review["kind"], json!("acceptance"));
    assert_eq!(review["confirmation"], json!("observed-external"));
    assert_eq!(
        fs::read_to_string(&path).expect("task after accept"),
        before
    );
}

#[test]
fn renumber_keeps_edit_stales_without_accrediting_and_keeps_review_history() {
    let root = unique_project("renumber");
    write_task(
        &root,
        "To Do",
        &["First criterion holds", "Second criterion renders fast"],
    );
    let support = add_verified(&root, "2");
    let support_id = support["id"].as_str().expect("support id").to_string();
    let evaluated = run_json(
        &root,
        &[
            "task",
            "evidence",
            "evaluate",
            "TASK-1",
            "--criterion",
            "2",
            "--producer",
            "reviewer",
            "--method",
            "scope-check",
            "--verdict",
            "relevant",
            "--support",
            &support_id,
            "--json",
        ],
    );
    let evaluation_id = evaluated["id"].as_str().expect("evaluation id").to_string();

    // Renumber: same text inserted before keeps identity #3.
    write_task(
        &root,
        "To Do",
        &[
            "Inserted first criterion",
            "First criterion holds",
            "Second criterion renders fast",
        ],
    );
    let view = dossier(&root, &[]);
    let kept = view["criteria"]
        .as_array()
        .expect("criteria")
        .iter()
        .find(|criterion| criterion["criterionText"] == json!("Second criterion renders fast"))
        .expect("kept criterion");
    assert_eq!(kept["currentIndex"], json!(3));
    assert_eq!(kept["fulfilledByVerifiedSupport"], json!(true));
    assert_eq!(view["evidence"]["historical"], json!([]));

    // Edit one character: new text gets nothing; old group is
    // history with its evaluation preserved (AC2).
    write_task(
        &root,
        "To Do",
        &[
            "Inserted first criterion",
            "First criterion holds",
            "Second criterion renders fasT",
        ],
    );
    let view = dossier(&root, &[]);
    let current = &view["criteria"][2];
    assert_eq!(current["historical"], json!(false));
    assert_eq!(current["fulfilledByVerifiedSupport"], json!(false));
    assert_eq!(current["gaps"][0]["code"], json!("missing"));
    let historical = view["criteria"]
        .as_array()
        .expect("criteria")
        .iter()
        .find(|criterion| criterion["historical"] == json!(true))
        .expect("historical criterion");
    assert_eq!(historical["supportRecordIds"], json!([support_id]));
    assert!(historical["gaps"]
        .as_array()
        .expect("gaps")
        .iter()
        .any(|gap| gap["code"] == json!("stale")));
    assert!(historical["reviewDecisions"]
        .as_array()
        .expect("decisions")
        .iter()
        .any(|decision| decision["recordId"] == json!(evaluation_id)
            && decision["verdict"] == json!("relevant")));
    let codes = intervention_codes(&view);
    assert!(
        codes.contains(&"evidence-stale:criterion-stale".to_string()),
        "{codes:?}"
    );
    assert!(
        codes.contains(&"evidence-pending:evidence-pending".to_string()),
        "{codes:?}"
    );
}

#[test]
fn unknown_result_blocks_blind_retry_until_reconcile() {
    let root = unique_project("unknown");
    write_task(&root, "To Do", &["Criterion holds"]);
    run_json(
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
            "exec-lost",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    let lost = run_json(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            "exec-lost",
            "--actor",
            "alice",
            "--now",
            "1900000010",
            "--lose-response",
            "--json",
        ],
    );
    assert_eq!(lost["delivery"]["responseLost"], json!(true));

    let view = dossier(&root, &["--request", "exec-lost", "--now", "1900000020"]);
    let execution = &view["observed"]["executions"][0];
    assert_eq!(execution["phase"], json!("unknown-result"));
    assert_eq!(execution["unknownResult"], json!(true));
    let retry = control(&view, "retry");
    assert_eq!(retry["available"], json!(false));
    assert_eq!(retry["state"], json!("blocked-unknown-result"));
    assert!(retry["nextAction"]
        .as_str()
        .is_some_and(|next| next.contains("lookup")));
    assert_eq!(
        control(&view, "deliver")["state"],
        json!("blocked-unknown-result")
    );
    assert!(intervention_codes(&view).contains(&"unknown-result:result-indeterminate".to_string()));
    assert_eq!(
        view["handoff"]["unknownResultRequestIds"],
        json!(["exec-lost"])
    );
    assert_eq!(view["handoff"]["reconcileBeforeSuccessor"], json!(true));

    // Same cause + revision rebuilds the identical tray.
    let again = dossier(&root, &["--request", "exec-lost", "--now", "1900000020"]);
    let first_ids: Vec<&str> = view["interventions"]
        .as_array()
        .expect("interventions")
        .iter()
        .map(|entry| entry["id"].as_str().unwrap_or("?"))
        .collect();
    let again_ids: Vec<&str> = again["interventions"]
        .as_array()
        .expect("interventions")
        .iter()
        .map(|entry| entry["id"].as_str().unwrap_or("?"))
        .collect();
    assert_eq!(first_ids, again_ids);
    let unique: BTreeSet<&str> = first_ids.iter().copied().collect();
    assert_eq!(unique.len(), first_ids.len(), "tray must not duplicate");

    // Reconciliation through the existing flow resolves it; only
    // then does the observed result appear (no blind re-emission
    // happened from the dossier itself).
    let reconciled = run_json(
        &root,
        &[
            "task",
            "execution",
            "reconcile",
            "TASK-1",
            "--request",
            "exec-lost",
            "--actor",
            "alice",
            "--now",
            "1900000030",
            "--json",
        ],
    );
    assert_eq!(reconciled["projection"]["state"], json!("admitted"));
    let view = dossier(&root, &["--request", "exec-lost", "--now", "1900000040"]);
    assert_eq!(
        view["observed"]["executions"][0]["phase"],
        json!("observed-result")
    );
    assert!(!intervention_codes(&view).contains(&"unknown-result:result-indeterminate".to_string()));
    assert_eq!(control(&view, "retry")["state"], json!("unavailable"));
}

#[tokio::test]
async fn admitted_phase_is_acuse_not_result() {
    let root = unique_project("acuse");
    write_task(&root, "To Do", &["Criterion holds"]);
    let project = ProjectContext::open(&root).expect("open project");
    let tasks = hodei_boards_backlog::task::load_all_tasks(&project).expect("load tasks");
    let task = &tasks[0];
    let service = task_execution_open(&project);
    let current = current_binding(&project, task).expect("binding");
    let request = hodei_boards::task_execution::build_local_request(
        &project,
        task,
        1,
        "alice",
        hodei_boards_core::ExecutionRoute::ReferenceHarness,
        None,
        Some("exec-acuse".to_string()),
        5,
        1_900_000_000,
    )
    .expect("request");
    service
        .issue(&request, false, 1_900_000_000)
        .await
        .expect("issue");
    let mut harness = ReferenceExecutor::new();
    let minted = harness.consume(&request, false, 1, 1_900_000_010);
    assert_eq!(minted.len(), 2);
    // Ingest only the admission: acuse without observed result.
    service
        .ingest_receipt("exec-acuse", &minted[0], &current, false, 1_900_000_010)
        .await
        .expect("ingest admitted");
    let view = task_dossier::dossier_local_async(
        &project,
        "TASK-1",
        &["exec-acuse".to_string()],
        1_900_000_020,
    )
    .await
    .expect("dossier");
    let encoded = serde_json::to_value(&view).expect("encode");
    assert_eq!(
        encoded["observed"]["executions"][0]["phase"],
        json!("acknowledged")
    );
    assert_eq!(
        encoded["observed"]["executions"][0]["receipts"][0]["kind"],
        json!("admitted")
    );
    assert!(encoded["handoff"]["candidateReceiptIds"]
        .as_array()
        .expect("cands")
        .is_empty());
    service
        .ingest_receipt("exec-acuse", &minted[1], &current, false, 1_900_000_030)
        .await
        .expect("ingest result");
    let view = task_dossier::dossier_local_async(
        &project,
        "TASK-1",
        &["exec-acuse".to_string()],
        1_900_000_040,
    )
    .await
    .expect("dossier after result");
    let encoded = serde_json::to_value(&view).expect("encode");
    assert_eq!(
        encoded["observed"]["executions"][0]["phase"],
        json!("observed-result")
    );
    assert_eq!(
        encoded["handoff"]["candidateReceiptIds"]
            .as_array()
            .expect("cands")
            .len(),
        1
    );
}

// Helper so the service-level test opens the same local journal
// the dossier reads (one store per project, not one per call).
fn task_execution_open(project: &ProjectContext) -> ExecutionService {
    hodei_boards::task_execution::open_local(project).expect("open local execution service")
}

#[test]
fn controls_only_when_adapter_offers_and_handoff_without_reservation() {
    let root = unique_project("controls");
    let path = write_task(&root, "To Do", &["Criterion holds"]);
    let before = fs::read_to_string(&path).expect("task before");
    let support = add_verified(&root, "1");
    let support_id = support["id"].as_str().expect("support id").to_string();
    let claimed = run_json(
        &root,
        &["task", "claim", "TASK-1", "--actor", "alice", "--json"],
    );
    let generation = claimed["generation"].as_u64().expect("claim generation");
    let locks_before: Vec<PathBuf> = list_files(&root.join("backlog/.locks"));

    run_json(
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
            "exec-controls",
            "--now",
            "1900000000",
            "--json",
        ],
    );
    run_json(
        &root,
        &[
            "task",
            "execution",
            "deliver",
            "TASK-1",
            "--request",
            "exec-controls",
            "--actor",
            "alice",
            "--now",
            "1900000010",
            "--json",
        ],
    );

    let view = dossier(&root, &["--request", "exec-controls"]);
    // Real controls of the reference base.
    assert_eq!(control(&view, "orient")["available"], json!(true));
    assert_eq!(
        control(&view, "request-execution")["available"],
        json!(true)
    );
    assert_eq!(control(&view, "reconcile")["available"], json!(true));
    assert_eq!(control(&view, "deliver")["available"], json!(false));
    // Absent controls stay absent with the honest reason.
    for (id, marker) in [
        ("pause", "no pause operation"),
        ("cancel", "no cancel operation"),
        ("adopt", "no adoption operation"),
    ] {
        let entry = control(&view, id);
        assert_eq!(entry["available"], json!(false), "{id}");
        assert_eq!(entry["state"], json!("unavailable"), "{id}");
        assert!(
            entry["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains(marker)),
            "{id}: {entry}"
        );
    }
    // Claim is a reference: same generation after dossier reads.
    assert_eq!(view["observed"]["claim"]["generation"], json!(generation));
    assert_eq!(view["observed"]["claim"]["holderSubject"], json!("alice"));
    let again = dossier(&root, &["--request", "exec-controls"]);
    assert_eq!(again["observed"]["claim"]["generation"], json!(generation));
    assert_eq!(list_files(&root.join("backlog/.locks")), locks_before);
    // Handoff conserves candidate + fulfilling evidence + checkpoint.
    assert_eq!(
        view["handoff"]["candidateReceiptIds"]
            .as_array()
            .expect("cands")
            .len(),
        1
    );
    assert_eq!(view["handoff"]["fulfillingRecordIds"], json!([support_id]));
    assert_eq!(
        view["handoff"]["capsule"]["capsuleId"],
        view["capsule"]["capsuleId"]
    );
    assert_eq!(
        view["handoff"]["capsule"]["checkpointManifestDigest"],
        view["capsule"]["checkpoint"]["manifestDigest"]
    );
    assert_eq!(view["handoff"]["createsReservation"], json!(false));
    assert_eq!(view["handoff"]["reexecutesWork"], json!(false));
    assert_eq!(fs::read_to_string(&path).expect("task after"), before);

    // The tray drives the shared UX-01 keyboard focus list.
    let ids: Vec<String> = view["interventions"]
        .as_array()
        .expect("interventions")
        .iter()
        .map(|entry| entry["id"].as_str().expect("id").to_string())
        .collect();
    let mut focus = FocusList::new_loading();
    focus.set_ready(ids.clone());
    assert_eq!(focus.focused_id().map(str::to_string), ids.first().cloned());
    focus.move_next();
    if ids.len() > 1 {
        assert_eq!(focus.focused_id().map(str::to_string), ids.get(1).cloned());
    }
    focus.move_end();
    assert_eq!(focus.focused_id().map(str::to_string), ids.last().cloned());
    focus.move_next();
    assert_eq!(focus.focused_id().map(str::to_string), ids.last().cloned());
}

fn list_files(dir: &Path) -> Vec<PathBuf> {
    match fs::read_dir(dir) {
        Ok(entries) => {
            let mut out: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
            out.sort();
            out
        }
        Err(_) => Vec::new(),
    }
}

#[test]
fn questions_and_decisions_join_chronology_and_tray() {
    let root = unique_project("questions");
    let path = task_path(&root);
    fs::create_dir_all(path.parent().expect("parent")).expect("tasks dir");
    fs::write(
        &path,
        "---\nid: TASK-1\ntitle: Dossier Work\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Criterion holds\n<!-- AC:END -->\n\n## Questions & answers\n\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-01T00:00:00Z\n\n> Which store?\n\nAnswered 2026-01-02T00:00:00Z\n\n> Shared store.\n\nDecision: decision-1 <!-- promotion: promo-dossier-1 -->\n\n### Q2\n\nAsked 2026-01-03T00:00:00Z\n\n> Open question?\n<!-- SECTION:QUESTIONS:END -->\n",
    )
    .expect("write task with questions");
    fs::write(
        root.join("backlog/decisions/decision-1.md"),
        "---\nid: decision-1\ntitle: Use the shared store\nstatus: accepted\ndate: '2026-01-02T00:00:00Z'\nsource_question: TASK-1#q1\nanswer_promotion: promo-dossier-1\n---\n\n## Context\n\n<!-- SECTION:CONTEXT:BEGIN -->\nCtx.\n<!-- SECTION:CONTEXT:END -->\n\n## Decision\n\n<!-- SECTION:DECISION:BEGIN -->\nShared.\n<!-- SECTION:DECISION:END -->\n\n## Consequences\n\n<!-- SECTION:CONSEQUENCES:BEGIN -->\nCons.\n<!-- SECTION:CONSEQUENCES:END -->\n",
    )
    .expect("write decision");
    let view = dossier(&root, &[]);
    assert_eq!(view["observed"]["questions"][0]["answered"], json!(true));
    assert_eq!(view["observed"]["questions"][1]["answered"], json!(false));
    assert!(view["observed"]["decisions"]
        .as_array()
        .expect("decisions")
        .iter()
        .any(|decision| decision["id"] == json!("decision-1")));
    let kinds: Vec<&str> = view["chronology"]
        .as_array()
        .expect("chronology")
        .iter()
        .map(|entry| entry["kind"].as_str().unwrap_or("?"))
        .collect();
    assert!(kinds.contains(&"task-question"), "{kinds:?}");
    assert!(kinds.contains(&"project-decision"), "{kinds:?}");
    assert!(intervention_codes(&view).contains(&"question-open:question-open".to_string()));
    let question_entry = view["interventions"]
        .as_array()
        .expect("interventions")
        .iter()
        .find(|entry| entry["kind"] == json!("question-open"))
        .expect("question intervention");
    assert_eq!(question_entry["resolutionFlow"], json!("task answer"));
    assert!(question_entry["nextAction"]
        .as_str()
        .is_some_and(|next| next.contains("answer question 2")));
}

fn write_promoted_dossier_task(root: &Path, promotion: &str) {
    let path = task_path(root);
    fs::create_dir_all(path.parent().expect("tasks dir")).expect("tasks dir");
    fs::write(
        &path,
        format!(
            "---\nid: TASK-1\ntitle: Dossier Work\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Criterion holds\n<!-- AC:END -->\n\n## Questions & answers\n\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-01T00:00:00Z\n\n> Which store?\n\nAnswered 2026-01-02T00:00:00Z\n\n> Shared store.\n\nDecision: decision-1 <!-- promotion: {promotion} -->\n<!-- SECTION:QUESTIONS:END -->\n"
        ),
    )
    .expect("write promoted task");
}

fn write_dossier_decision(
    root: &Path,
    archived: bool,
    source_question: Option<&str>,
    promotion: Option<&str>,
) {
    let source_line = source_question
        .map(|source| format!("source_question: {source}\n"))
        .unwrap_or_default();
    let promotion_line = promotion
        .map(|promo| format!("answer_promotion: {promo}\n"))
        .unwrap_or_default();
    let dir = if archived {
        root.join("backlog/archive/decisions")
    } else {
        root.join("backlog/decisions")
    };
    fs::create_dir_all(&dir).expect("decisions dir");
    fs::write(
        dir.join("decision-1.md"),
        format!(
            "---\nid: decision-1\ntitle: Use the shared store\nstatus: accepted\ndate: '2026-01-02T00:00:00Z'\n{source_line}{promotion_line}---\n\n## Context\n\n<!-- SECTION:CONTEXT:BEGIN -->\nCtx.\n<!-- SECTION:CONTEXT:END -->\n\n## Decision\n\n<!-- SECTION:DECISION:BEGIN -->\nShared.\n<!-- SECTION:DECISION:END -->\n\n## Consequences\n\n<!-- SECTION:CONSEQUENCES:BEGIN -->\nCons.\n<!-- SECTION:CONSEQUENCES:END -->\n"
        ),
    )
    .expect("write decision");
}

fn dossier_linked_decision(view: &Value) -> Option<String> {
    view["observed"]["questions"][0]["decisionId"]
        .as_str()
        .map(str::to_string)
}

fn cli_view_shows_linked_decision(root: &Path) -> bool {
    let plain = stdout(&run(root, &["task", "view", "TASK-1", "--plain"]));
    plain.contains("Project decision: decision-1")
}

#[test]
fn dossier_links_a_valid_promotion_like_the_task_view() {
    let root = unique_project("promoted-link");
    write_promoted_dossier_task(&root, "promo-linked-1");
    write_dossier_decision(&root, false, Some("TASK-1#q1"), Some("promo-linked-1"));
    let view = dossier(&root, &[]);
    assert_eq!(
        dossier_linked_decision(&view).as_deref(),
        Some("decision-1")
    );
    assert_eq!(
        view["observed"]["decisions"]
            .as_array()
            .expect("decisions")
            .len(),
        1
    );
    assert!(cli_view_shows_linked_decision(&root));
}

#[test]
fn dossier_never_links_a_reused_decision_id() {
    let root = unique_project("reused-decision-id");
    write_promoted_dossier_task(&root, "promo-mine-1");
    // The id was reused by a decision promoted from another task
    // and another promotion: the task view reports it unavailable,
    // so the dossier must not present it as linked.
    write_dossier_decision(&root, false, Some("TASK-2#q1"), Some("promo-other-1"));
    let view = dossier(&root, &[]);
    assert_eq!(dossier_linked_decision(&view), None);
    assert!(view["observed"]["decisions"]
        .as_array()
        .expect("decisions")
        .is_empty());
    let plain = stdout(&run(&root, &["task", "view", "TASK-1", "--plain"]));
    assert!(plain.contains("Project decision unavailable"), "{plain}");
    assert!(!cli_view_shows_linked_decision(&root));
}

#[test]
fn dossier_never_links_an_ambiguous_active_and_archived_id() {
    let root = unique_project("ambiguous-decision-id");
    write_promoted_dossier_task(&root, "promo-ambiguous-1");
    write_dossier_decision(&root, false, Some("TASK-1#q1"), Some("promo-ambiguous-1"));
    write_dossier_decision(&root, true, Some("TASK-1#q1"), Some("promo-ambiguous-1"));
    let view = dossier(&root, &[]);
    assert_eq!(dossier_linked_decision(&view), None);
    assert!(view["observed"]["decisions"]
        .as_array()
        .expect("decisions")
        .is_empty());
    let plain = stdout(&run(&root, &["task", "view", "TASK-1", "--plain"]));
    assert!(plain.contains("Project decision unavailable"), "{plain}");
}

#[tokio::test]
async fn api_matches_cli_and_foreign_scope_is_uniform() {
    let root = unique_project("api");
    write_task(&root, "To Do", &["Criterion holds"]);
    add_verified(&root, "1");
    let project = ProjectContext::open(&root).expect("open project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let app = local_router(state);
    let (status, api_view) =
        api_call(app.clone(), "GET", "/api/work/tasks/TASK-1/dossier", None).await;
    assert_eq!(status, StatusCode::OK, "{api_view}");
    let cli_view = dossier(&root, &[]);
    let mut api_stripped = api_view.clone();
    let mut cli_stripped = cli_view.clone();
    strip_clock_fields(&mut api_stripped);
    strip_clock_fields(&mut cli_stripped);
    assert_eq!(api_stripped, cli_stripped, "API/CLI dossier diverge");

    let (missing_status, missing_body) =
        api_call(app.clone(), "GET", "/api/work/tasks/TASK-99/dossier", None).await;
    assert_eq!(missing_status, StatusCode::NOT_FOUND);

    let (status, shell) = api_call(app.clone(), "GET", "/api/work/shell?actor=alice", None).await;
    assert_eq!(status, StatusCode::OK, "{shell}");
    let (status, _) = api_call(
        app.clone(),
        "POST",
        "/api/work/scope",
        Some(json!({
            "account": "other-tenant", "projectId": "proj-b",
            "sourceId": "src-b", "actor": "alice"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (foreign_status, foreign_body) =
        api_call(app.clone(), "GET", "/api/work/tasks/TASK-1/dossier", None).await;
    assert_eq!(foreign_status, StatusCode::NOT_FOUND);
    assert_eq!(foreign_body, missing_body, "foreign scope must not oracle");
    assert!(!foreign_body.to_string().contains("Dossier Work"));

    let (status, _) = api_call(
        app,
        "POST",
        "/api/work/scope",
        Some(json!({
            "account": shell["scope"]["account"],
            "projectId": shell["scope"]["projectId"],
            "sourceId": shell["scope"]["sourceId"], "actor": "alice"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[test]
fn missing_task_is_uniform_not_found() {
    let root = unique_project("missing");
    write_task(&root, "To Do", &["Criterion holds"]);
    let output = run(&root, &["dossier", "TASK-99", "--json"]);
    assert!(!output.status.success());
    assert!(
        stdout(&output).contains("task not found") || stderr(&output).contains("task not found")
    );
}
