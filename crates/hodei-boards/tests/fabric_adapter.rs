//! HDB-38 (INT-02) integration: durable Fabric adapter over the
//! INT-01 outbox — mapping registration, run linking, paginated
//! observation with cursor resume/dedup/gaps, start guards, and
//! declared publications assessed by custody without downloads.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::fabric_adapter::{FabricService, FabricServiceError, JsonFixtureFabricDriver};
use hodei_boards::task_execution::ExecutionService;
use hodei_boards_core::extension::TaskIdentity;
use hodei_boards_core::{
    context_hrn, criterion_identity, CriterionBinding, DelegationGrant, ExecutionLimits,
    ExecutionRequest, ExecutionRoute, FabricError, FabricReexecution, FabricStartAuthorization,
    FabricStartSpec, VerifiedPrincipal, WorkOrderRef, EXECUTION_ACTION, EXECUTION_SCHEMA_VERSION,
    PRINCIPAL_SERVICE_ACCOUNT, PRINCIPAL_USER, PROVIDER_HOSTED_SQL,
};
use hodei_boards_store::{OperationStore, SqliteOperationStore};

const NOW: i64 = 1_900_000_000;
const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn requester() -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: "hrn:hodei:iam:global:acme:User/alice".to_string(),
        kind: PRINCIPAL_USER.to_string(),
        account: Some("acme".to_string()),
    }
}

fn effective() -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: "hrn:hodei:iam:global:acme:ServiceAccount/runner".to_string(),
        kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
        account: Some("acme".to_string()),
    }
}

fn delegation() -> DelegationGrant {
    DelegationGrant {
        grant_id: "grant-1".to_string(),
        executor_subject: effective().subject.clone(),
        executor_kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
        executor_account: Some("acme".to_string()),
        delegator_subject: requester().subject.clone(),
        delegator_kind: PRINCIPAL_USER.to_string(),
        delegator_account: Some("acme".to_string()),
        account: "acme".to_string(),
        actions: vec![EXECUTION_ACTION.to_string()],
        resources: vec!["HDB-1".to_string()],
        expires_at_unix: NOW + 3600,
    }
}

fn sample_request(id: &str, route: ExecutionRoute) -> ExecutionRequest {
    let text = "Criterion holds";
    ExecutionRequest {
        schema_version: EXECUTION_SCHEMA_VERSION.to_string(),
        request_id: id.to_string(),
        provider: PROVIDER_HOSTED_SQL.to_string(),
        identity: TaskIdentity {
            account: "acme".to_string(),
            source_id: "home-repo".to_string(),
            task_id: "HDB-1".to_string(),
            incarnation: Some("inc-1".to_string()),
        },
        task_revision: REVISION.to_string(),
        criterion: CriterionBinding {
            criterion_hash: criterion_identity(text),
            criterion_text: text.to_string(),
            criterion_index: Some(1),
        },
        requester: requester(),
        effective_actor: effective(),
        delegation: Some(delegation()),
        route,
        destination: "dest".to_string(),
        limits: ExecutionLimits {
            max_deliveries: 5,
            deadline_unix: NOW + 3600,
        },
        work_order_ref: (route == ExecutionRoute::Factory).then(|| WorkOrderRef::factory("wo-1")),
        context_capsule_id: None,
        issued_at_unix: NOW,
    }
}

fn services() -> (
    Arc<ExecutionService>,
    Arc<SqliteOperationStore>,
    FabricService,
) {
    let store = Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let source = context_hrn("acme", "BacklogSource", "home-repo").expect("source hrn");
    let executions = Arc::new(
        ExecutionService::new(store.clone() as Arc<dyn OperationStore>, source).expect("exec"),
    );
    let fabric = FabricService::new(executions.clone(), store.clone() as Arc<dyn OperationStore>)
        .expect("fabric");
    (executions, store, fabric)
}

async fn issued(executions: &ExecutionService, request: &ExecutionRequest) {
    executions.issue(request, true, NOW).await.expect("issue");
}

fn fact(sequence: i64, origin: serde_json::Value, kind: &str) -> serde_json::Value {
    serde_json::json!({
        "envelope": {
            "run_id": "run-1",
            "sequence": sequence,
            "observed_at_unix": NOW,
            "origin": origin
        },
        "fact_kind": kind
    })
}

fn producer_origin() -> serde_json::Value {
    serde_json::json!({"kind": "from-producer", "producer_run_id": "prod-1"})
}

fn fixture_value(custody: Option<serde_json::Value>) -> serde_json::Value {
    let mut report_fact = fact(5, producer_origin(), "report_published");
    report_fact["report_published"] = serde_json::json!({
        "name": "summary",
        "outcome": "published",
        "stage_id": "stage-1",
        "bundle": {
            "publication_id": "pub-1",
            "format": "html",
            "entry_points": ["index.html"],
            "members": [
                {"rel_path": "index.html", "sha256": REVISION, "size_bytes": 10, "capture_id": "cap-1"},
                {"rel_path": "data.json", "sha256": SHA_B, "size_bytes": 20}
            ]
        }
    });
    let mut value = serde_json::json!({
        "start_reply": {"accepted_run_id": "run-9"},
        "pages": [
            {
                "run_id": "run-1",
                "facts": [
                    fact(2, producer_origin(), "run_phase_changed"),
                    fact(1, serde_json::json!({"kind": "fabric-only"}), "run_registered"),
                    fact(1, producer_origin(), "stage_observed")
                ],
                "next_page_token": "tok-1",
                "complete": false,
                "version": 1
            },
            {
                "run_id": "run-1",
                "facts": [
                    fact(4, serde_json::json!({"kind": "fabric-only"}), "run_concluded"),
                    report_fact
                ],
                "next_page_token": null,
                "complete": true,
                "version": 1
            }
        ],
        "status": {"snapshot": {
            "run_id": "run-1",
            "revision": "f5.abc123",
            "display_name": "Run One",
            "pipeline_key": "pipe-1",
            "state": "running",
            "coverage": {"observed_through": 5, "uncovered_through": 3, "stream_ended": false, "complete": false},
            "producer": "prod-1"
        }}
    });
    if let Some(custody) = custody {
        value["custody"] = custody;
    }
    value
}

fn start_spec() -> FabricStartSpec {
    FabricStartSpec {
        pipeline_key: "pipe-1".to_string(),
        display_name: "Run".to_string(),
        parameters: Vec::new(),
        job_id: None,
        reexecution: FabricReexecution::NotTolerated,
    }
}

fn allowed() -> FabricStartAuthorization {
    FabricStartAuthorization {
        endpoint_configured: true,
        authorized: true,
    }
}

#[tokio::test]
async fn register_preserves_distinct_references_and_replays_across_instances() {
    let (executions, store, fabric) = services();
    let request = sample_request("exec-reg", ExecutionRoute::Factory);
    issued(&executions, &request).await;

    let first = fabric.register("exec-reg").await.expect("register");
    assert!(!first.replayed);
    let mapping = &first.mapping;
    assert_eq!(mapping.request_id, "exec-reg");
    assert_eq!(mapping.identity, request.identity);
    assert_eq!(mapping.task_revision, request.task_revision);
    assert_eq!(mapping.criterion_hash, request.criterion.criterion_hash);
    assert_eq!(mapping.requester, request.requester);
    assert_eq!(mapping.effective_actor, request.effective_actor);
    assert_eq!(mapping.delegation, request.delegation);
    assert_eq!(mapping.work_order_ref, request.work_order_ref);
    assert_eq!(mapping.route, ExecutionRoute::Factory);
    assert_ne!(mapping.command_id, mapping.correlation);
    assert_eq!(mapping.correlation, "exec-reg");
    assert!(mapping.command_id.starts_with("boards-fabric-cmd-"));

    let replay = fabric.register("exec-reg").await.expect("replay");
    assert!(replay.replayed);
    assert_eq!(replay.mapping, first.mapping);

    // A fresh adapter over the same journal replays the same mapping.
    let source = executions.source_key().to_string();
    let executions2 = Arc::new(ExecutionService::new(store.clone(), source).expect("exec2"));
    let fabric2 =
        FabricService::new(executions2, store as Arc<dyn OperationStore>).expect("fabric2");
    let again = fabric2.register("exec-reg").await.expect("cross-instance");
    assert!(again.replayed);
    assert_eq!(again.mapping, first.mapping);

    // No issued request, no invented binding.
    assert_eq!(
        fabric.register("exec-unknown").await,
        Err(FabricServiceError::NotFound)
    );
    assert_eq!(fabric.mapping("exec-unknown").await.expect("none"), None);
}

#[tokio::test]
async fn observe_resumes_by_cursor_deduplicates_and_keeps_gap_visible() {
    let (executions, store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-obs", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric.register("exec-obs").await.expect("register");
    fabric
        .link_run("exec-obs", "run-1", "observed")
        .await
        .expect("link");

    let driver = JsonFixtureFabricDriver::from_json(&fixture_value(None)).expect("driver");
    let page1 = fabric
        .observe_page("exec-obs", &driver, 10)
        .await
        .expect("page1");
    assert_eq!(page1.status, "page");
    assert_eq!(page1.new_facts, 3);
    assert_eq!(page1.duplicates, 0);
    assert_eq!(page1.cursor_token.as_deref(), Some("tok-1"));
    assert!(page1.coverage.partial);
    assert!(page1.coverage.gaps.is_empty());

    // Fresh adapter instance over the same journal resumes at tok-1.
    let source = executions.source_key().to_string();
    let executions2 = Arc::new(ExecutionService::new(store.clone(), source).expect("exec2"));
    let fabric2 =
        FabricService::new(executions2, store as Arc<dyn OperationStore>).expect("fabric2");
    let driver2 = JsonFixtureFabricDriver::from_json(&fixture_value(None)).expect("driver2");
    let page2 = fabric2
        .observe_page("exec-obs", &driver2, 10)
        .await
        .expect("page2");
    assert_eq!(
        driver2.calls().await,
        vec!["ObserveRun:tok-1:10".to_string()]
    );
    assert_eq!(page2.new_facts, 2);
    assert_eq!(page2.cursor_token, None);
    // Sequence 3 was never delivered: the gap stays visible and the
    // stream is partial even though the last page said complete.
    assert_eq!(page2.coverage.gaps, vec![3]);
    assert!(!page2.coverage.complete);
    assert!(page2.coverage.partial);
    assert_eq!(page2.coverage.observed_sequences, vec![1, 2, 4, 5]);

    // Re-delivery of both pages deduplicates by (origin, sequence).
    let replay1 = fabric2
        .observe_page("exec-obs", &driver2, 10)
        .await
        .expect("replay1");
    assert_eq!(replay1.new_facts, 0);
    assert_eq!(replay1.duplicates, 3);
    let replay2 = fabric2
        .observe_page("exec-obs", &driver2, 10)
        .await
        .expect("replay2");
    assert_eq!(replay2.new_facts, 0);
    assert_eq!(replay2.duplicates, 2);
    assert_eq!(replay2.coverage.gaps, vec![3]);

    let projection = fabric2.projection("exec-obs").await.expect("projection");
    assert_eq!(projection.facts.len(), 5);
    let sequences: Vec<i64> = projection
        .facts
        .iter()
        .map(|fact| fact.envelope.sequence)
        .collect();
    assert_eq!(sequences, vec![1, 1, 2, 4, 5]);
    assert_eq!(projection.coverage.duplicates_skipped, 5);
    assert_eq!(projection.live_fabric_interop, "not-run");
    assert_eq!(
        projection.proto_revision,
        "7f9da6bf505add115a3eb386b913135f66fbea59"
    );
}

#[tokio::test]
async fn foreign_run_page_is_refused_without_moving_cursor() {
    let (executions, _store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-foreign", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric.register("exec-foreign").await.expect("register");
    fabric
        .link_run("exec-foreign", "run-1", "observed")
        .await
        .expect("link");
    let mut value = fixture_value(None);
    value["pages"][0]["run_id"] = serde_json::json!("run-2");
    for fact in value["pages"][0]["facts"].as_array_mut().expect("facts") {
        fact["envelope"]["run_id"] = serde_json::json!("run-2");
    }
    let driver = JsonFixtureFabricDriver::from_json(&value).expect("driver");
    let error = fabric
        .observe_page("exec-foreign", &driver, 10)
        .await
        .expect_err("foreign refused");
    assert_eq!(error, FabricServiceError::ForeignRun);
    let projection = fabric.projection("exec-foreign").await.expect("projection");
    assert!(projection.facts.is_empty());
    assert_eq!(projection.pages_ingested, 0);
    assert_eq!(projection.cursor_token, None);
}

#[tokio::test]
async fn start_guards_route_endpoint_and_authorization_before_driver() {
    let (executions, _store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-factory", ExecutionRoute::Factory),
    )
    .await;
    issued(
        &executions,
        &sample_request("exec-ext", ExecutionRoute::ExternalRunner),
    )
    .await;
    let driver = JsonFixtureFabricDriver::from_json(&fixture_value(None)).expect("driver");

    // Factory route with WorkOrderRef: observed, never re-started.
    let error = fabric
        .start_run("exec-factory", &allowed(), start_spec(), &driver)
        .await
        .expect_err("factory start refused");
    assert_eq!(
        error,
        FabricServiceError::Contract(FabricError::FactoryRouteForbidden)
    );
    assert!(driver.calls().await.is_empty());

    // No endpoint configured.
    let error = fabric
        .start_run(
            "exec-ext",
            &FabricStartAuthorization {
                endpoint_configured: false,
                authorized: true,
            },
            start_spec(),
            &driver,
        )
        .await
        .expect_err("no endpoint");
    assert_eq!(
        error,
        FabricServiceError::Contract(FabricError::NoEndpointConfigured)
    );
    assert!(driver.calls().await.is_empty());

    // Not authorized.
    let error = fabric
        .start_run(
            "exec-ext",
            &FabricStartAuthorization {
                endpoint_configured: true,
                authorized: false,
            },
            start_spec(),
            &driver,
        )
        .await
        .expect_err("unauthorized");
    assert_eq!(
        error,
        FabricServiceError::Contract(FabricError::StartNotAuthorized)
    );
    assert!(driver.calls().await.is_empty());

    // Happy path: accepted reply links the provider's run id.
    let report = fabric
        .start_run("exec-ext", &allowed(), start_spec(), &driver)
        .await
        .expect("start");
    assert_eq!(report.rpc, "StartRun");
    assert_eq!(report.accepted_run_id.as_deref(), Some("run-9"));
    assert!(report.linked);
    assert_eq!(report.correlation, "exec-ext");
    let calls = driver.calls().await;
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0].starts_with("StartRun:boards-fabric-cmd-"),
        "{calls:?}"
    );

    let projection = fabric.projection("exec-ext").await.expect("projection");
    assert_eq!(projection.fabric_run_id.as_deref(), Some("run-9"));
    assert_eq!(projection.run_link_via.as_deref(), Some("start-run"));
    assert_eq!(projection.start_attempts.len(), 1);
    assert_eq!(projection.start_attempts[0].rpc, "StartRun");

    // Observing never starts: no further StartRun call appears.
    let before = driver.calls().await.len();
    let _ = fabric
        .projection("exec-ext")
        .await
        .expect("projection again");
    assert_eq!(driver.calls().await.len(), before);
}

#[tokio::test]
async fn tolerated_start_uses_its_own_rpc_and_rejection_stays_unlinked() {
    let (executions, _store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-tol", ExecutionRoute::ExternalRunner),
    )
    .await;
    issued(
        &executions,
        &sample_request("exec-rej", ExecutionRoute::ExternalRunner),
    )
    .await;
    let driver = JsonFixtureFabricDriver::from_json(&fixture_value(None)).expect("driver");
    let mut spec = start_spec();
    spec.reexecution = FabricReexecution::Tolerated;
    let report = fabric
        .start_run("exec-tol", &allowed(), spec, &driver)
        .await
        .expect("tolerated start");
    assert_eq!(report.rpc, "StartReexecutableRun");
    assert!(driver.calls().await[0].starts_with("StartReexecutableRun:"));

    let mut rejected_value = fixture_value(None);
    rejected_value["start_reply"] = serde_json::json!({
        "rejected": {"kind": "conflict", "id": "boards-fabric-cmd-x", "detail": "same command, different content"}
    });
    let rejecting = JsonFixtureFabricDriver::from_json(&rejected_value).expect("rejecting");
    let report = fabric
        .start_run("exec-rej", &allowed(), start_spec(), &rejecting)
        .await
        .expect("rejected start");
    assert_eq!(report.accepted_run_id, None);
    assert!(!report.linked);
    assert_eq!(report.rejected.expect("rejection").kind, "conflict");
    let projection = fabric.projection("exec-rej").await.expect("projection");
    assert_eq!(projection.fabric_run_id, None);
    assert_eq!(projection.start_attempts.len(), 1);
    assert_eq!(
        projection.start_attempts[0].rejected_kind.as_deref(),
        Some("conflict")
    );
}

#[tokio::test]
async fn publication_stays_declared_until_custody_and_never_accredits() {
    let (executions, _store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-pub", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric.register("exec-pub").await.expect("register");
    fabric
        .link_run("exec-pub", "run-1", "observed")
        .await
        .expect("link");

    // No custody capability in this fixture: declared-unverified.
    let driver = JsonFixtureFabricDriver::from_json(&fixture_value(None)).expect("driver");
    fabric
        .observe_all("exec-pub", &driver, 10, 10)
        .await
        .expect("observe all");
    let custody_report = fabric
        .refresh_custody("exec-pub", &driver)
        .await
        .expect("custody absent");
    assert!(!custody_report.capability_available);

    let status = fabric
        .refresh_status("exec-pub", &driver)
        .await
        .expect("status");
    assert_eq!(status.state, "snapshot");
    assert_eq!(status.revision.as_deref(), Some("f5.abc123"));

    let projection = fabric.projection("exec-pub").await.expect("projection");
    assert_eq!(projection.publications.len(), 1);
    let publication = &projection.publications[0];
    assert_eq!(publication.availability.as_str(), "declared-unverified");
    assert!(!publication.accredits_criterion);
    assert_eq!(publication.members.len(), 2);
    assert_eq!(publication.members[0].custody_matched, None);
    assert_eq!(projection.publication_evidence.len(), 1);
    let record = &projection.publication_evidence[0];
    assert_eq!(record.knowledge_class.as_str(), "declared");
    assert_eq!(record.result.expect("result").as_str(), "not-run");
    // Status edges travel with the projection coverage.
    assert_eq!(projection.coverage.status_uncovered_through, Some(3));
    assert!(projection
        .coverage
        .reasons
        .iter()
        .any(|reason| reason == "status-uncovered-through"));
    assert!(projection.coverage.partial);

    // Partial custody (one member sealed, more held): still missing.
    let partial_custody = serde_json::json!({
        "sealed": [{"name": "index.html", "digest": format!("sha256:{REVISION}"), "size_bytes": 10}],
        "held": ["data.json"],
        "takes_more": true,
        "expired": false
    });
    let partial_driver =
        JsonFixtureFabricDriver::from_json(&fixture_value(Some(partial_custody))).expect("partial");
    let report = fabric
        .refresh_custody("exec-pub", &partial_driver)
        .await
        .expect("partial custody");
    assert!(report.capability_available);
    assert_eq!(report.sealed_count, 1);
    assert!(report.takes_more);
    let projection = fabric
        .projection("exec-pub")
        .await
        .expect("projection partial");
    let publication = &projection.publications[0];
    assert_eq!(publication.availability.as_str(), "custody-missing");
    assert_eq!(publication.members[0].custody_matched, Some(true));
    assert_eq!(publication.members[1].custody_matched, Some(false));
    assert!(publication
        .limitations
        .iter()
        .any(|note| note.starts_with("custody-missing-members:data.json")));

    // Full custody seals availability — and still accredits nothing.
    let full_custody = serde_json::json!({
        "sealed": [
            {"name": "index.html", "digest": REVISION, "size_bytes": 10},
            {"name": "data.json", "digest": format!("sha256:{SHA_B}"), "size_bytes": 20}
        ],
        "held": [],
        "takes_more": false,
        "expired": false
    });
    let full_driver =
        JsonFixtureFabricDriver::from_json(&fixture_value(Some(full_custody))).expect("full");
    fabric
        .refresh_custody("exec-pub", &full_driver)
        .await
        .expect("full custody");
    let projection = fabric
        .projection("exec-pub")
        .await
        .expect("projection full");
    let publication = &projection.publications[0];
    assert_eq!(publication.availability.as_str(), "custody-sealed");
    assert!(!publication.accredits_criterion);
    let record = &projection.publication_evidence[0];
    let derived = hodei_boards_core::derive_support_state(record, true, |_| {
        hodei_boards_core::ArtifactState::Available
    });
    assert!(!derived.fulfills());

    // Listing publications never downloaded bytes and never called
    // an invented RPC: the driver log holds only real proto verbs.
    for driver in [&driver, &partial_driver, &full_driver] {
        for call in driver.calls().await {
            assert!(
                call.starts_with("ObserveRun:")
                    || call.starts_with("GetRunStatus:")
                    || call.starts_with("ReadCustody")
                    || call.starts_with("StartRun:")
                    || call.starts_with("StartReexecutableRun:"),
                "unexpected driver call {call}"
            );
            assert!(!call.contains("Artifact"), "{call}");
            assert!(!call.contains("ListReports"), "{call}");
        }
    }
    // The second status refresh sent the held revision.
    assert!(driver
        .calls()
        .await
        .iter()
        .any(|call| call == "GetRunStatus:none"));
}

#[tokio::test]
async fn observe_refusal_is_visible_and_advances_nothing() {
    let (executions, _store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-ref", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric.register("exec-ref").await.expect("register");
    fabric
        .link_run("exec-ref", "run-1", "observed")
        .await
        .expect("link");
    let driver = JsonFixtureFabricDriver::from_json(&fixture_value(None)).expect("driver");
    let report = fabric
        .observe_page("exec-ref", &driver, 0)
        .await
        .expect("refusal report");
    assert_eq!(report.status, "refused");
    assert_eq!(report.refusal_tag.as_deref(), Some("non_positive_limit"));
    assert_eq!(report.new_facts, 0);
    assert_eq!(report.pages_ingested, 0);
    let projection = fabric.projection("exec-ref").await.expect("projection");
    assert!(projection.facts.is_empty());
    assert!(projection.coverage.partial);
}

fn unique_project(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!(
        "hdb38-fabric-{label}-{}-{nanos}",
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
        "\"project_name\": \"Fabric Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    fs::write(
        root.join("backlog/tasks/task-1 - Fabric Work.md"),
        "---\nid: TASK-1\ntitle: Fabric Work\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Fabric evidence associates without closing\n<!-- AC:END -->\n",
    )
    .expect("write task");
    root
}

fn run_bin(project: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_FABRIC_ENDPOINT")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run binary")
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

#[test]
fn cli_fabric_flow_never_touches_task_and_reports_not_run_without_endpoint() {
    let root = unique_project("cli");
    let task_file = root.join("backlog/tasks/task-1 - Fabric Work.md");
    let before = fs::read(&task_file).expect("task bytes");
    let fixture = root.join("fixture.json");
    fs::write(
        &fixture,
        serde_json::to_string_pretty(&fixture_value(None)).expect("fixture json"),
    )
    .expect("write fixture");
    let fixture_arg = fixture.to_str().expect("fixture path");

    let _issued = run_ok(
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
            "external-runner",
            "--request-id",
            "exec-cli-fabric",
            "--now",
            "1900000000",
            "--json",
        ],
    );

    // Without a fixture/endpoint, driver operations are honest NOT_RUN errors.
    let not_run = run_bin(
        &root,
        &[
            "task",
            "fabric",
            "observe",
            "TASK-1",
            "--request",
            "exec-cli-fabric",
            "--json",
        ],
    );
    assert_ne!(not_run.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&not_run.stderr).contains("not-run"),
        "stderr: {}",
        String::from_utf8_lossy(&not_run.stderr)
    );

    let registered = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "register",
            "TASK-1",
            "--request",
            "exec-cli-fabric",
            "--json",
        ],
    );
    assert_eq!(registered["replayed"], false);
    assert_eq!(registered["mapping"]["requestId"], "exec-cli-fabric");
    assert_eq!(registered["mapping"]["correlation"], "exec-cli-fabric");

    let linked = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "link",
            "TASK-1",
            "--request",
            "exec-cli-fabric",
            "--run",
            "run-1",
            "--json",
        ],
    );
    assert_eq!(linked["fabricRunId"], "run-1");
    assert_eq!(linked["via"], "observed");

    // Start without --authorize fails before any driver-built start.
    let unauthorized = run_bin(
        &root,
        &[
            "task",
            "fabric",
            "start",
            "TASK-1",
            "--request",
            "exec-cli-fabric",
            "--fixture",
            fixture_arg,
            "--json",
        ],
    );
    assert_ne!(unauthorized.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&unauthorized.stderr).contains("not authorized"),
        "stderr: {}",
        String::from_utf8_lossy(&unauthorized.stderr)
    );

    let observed = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "observe",
            "TASK-1",
            "--request",
            "exec-cli-fabric",
            "--fixture",
            fixture_arg,
            "--json",
        ],
    );
    assert_eq!(
        observed["projection"]["facts"]
            .as_array()
            .expect("facts")
            .len(),
        5
    );
    assert_eq!(
        observed["projection"]["coverage"]["gaps"],
        serde_json::json!([3])
    );
    assert_eq!(observed["projection"]["coverage"]["partial"], true);
    assert_eq!(observed["projection"]["liveFabricInterop"], "not-run");
    assert_eq!(
        observed["projection"]["publications"][0]["availability"],
        "declared-unverified"
    );
    assert_eq!(
        observed["projection"]["publications"][0]["accreditsCriterion"],
        false
    );

    let shown = run_ok(
        &root,
        &[
            "task",
            "fabric",
            "show",
            "TASK-1",
            "--request",
            "exec-cli-fabric",
            "--json",
        ],
    );
    assert_eq!(shown["fabricRunId"], "run-1");
    assert_eq!(shown["facts"].as_array().expect("facts").len(), 5);

    assert_eq!(fs::read(&task_file).expect("after"), before);
    let _ = fs::remove_dir_all(&root);
}
