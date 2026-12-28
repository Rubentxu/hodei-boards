//! HDB-38 (INT-02) integration: durable Fabric adapter over the
//! INT-01 outbox — mapping registration, run linking, paginated
//! observation with cursor resume/dedup/gaps, start guards, and
//! declared publications assessed by custody without downloads.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::fabric_adapter::{
    build_fabric_repeat_view, build_fabric_trace, validation_equivalence_key, FabricService,
    FabricServiceError, FabricShare, FabricTraceContext, JsonFixtureFabricDriver,
    FABRIC_SHARE_KIND, FABRIC_START_KIND,
};
use hodei_boards::task_execution::ExecutionService;
use hodei_boards_core::extension::TaskIdentity;
use hodei_boards_core::{
    context_hrn, criterion_identity, evidence_rewrite_status, CriterionBinding, DelegationGrant,
    ExecutionLimits, ExecutionRequest, ExecutionRoute, FabricAvailability, FabricError,
    FabricFactIdentity, FabricIdentity, FabricIdentityKind, FabricMapping, FabricMemberRef,
    FabricParameterValue, FabricPublicationRef, FabricReexecution, FabricReportOutcome,
    FabricRunParameter, FabricRunStatusSnapshot, FabricStartAuthorization, FabricStartSpec,
    FabricStatusCoverage, PushPublication, PushRefPublication, PushRefState, ReferenceExecutor,
    RewritePair, VerifiedPrincipal, WorkOrderRef, EXECUTION_ACTION, EXECUTION_SCHEMA_VERSION,
    PRINCIPAL_SERVICE_ACCOUNT, PRINCIPAL_USER, PROVIDER_HOSTED_SQL,
};
use hodei_boards_store::{
    payload_hash, OperationStore, OperationalReceiptInput, SqliteOperationStore,
};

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

// ---- HDB-94 (DIST-INT1) criterion traceability recorrido ----
//
// Controlled-environment Fabric results come from the JSON
// fixture driver (honest simulated executor, declared as such
// by `live_fabric_interop: "not-run"`); no real Fabric endpoint
// is claimed. The trace composes only existing references:
// the GIT3 confirmed push commit, the mapping's task revision
// and criterion identity, the linked Fabric run and its held
// status, and the declared publication member references.

const COMMIT_A: &str = concat!("1111111111", "1111111111", "1111111111", "1111111111");
const COMMIT_B: &str = concat!("2222222222", "2222222222", "2222222222", "2222222222");
const COMMIT_OLD: &str = concat!("3333333333", "3333333333", "3333333333", "3333333333");

fn old_task_revision() -> String {
    "d".repeat(64)
}

fn confirmed_push(commit: &str, task_id: Option<&str>) -> PushPublication {
    PushPublication {
        id: "push-trace-1".to_string(),
        remote_name: Some("origin".to_string()),
        remote_locator: None,
        remote_locator_digest: "digest-origin".to_string(),
        checkout_branch: None,
        worktree_root: None,
        common_dir: None,
        task_id: task_id.map(str::to_string),
        suggested_task_ids: Vec::new(),
        refs: vec![PushRefPublication {
            local_ref: "HEAD".to_string(),
            remote_ref: "refs/heads/main".to_string(),
            expected_commit: commit.to_string(),
            previous_remote_commit: COMMIT_OLD.to_string(),
            state: PushRefState::Confirmed,
            confirmed_by: Some("remote-reference".to_string()),
            provider_event_ids: Vec::new(),
            diagnostics: Vec::new(),
        }],
        event_digest: None,
        event_id: None,
        idempotency_key: None,
        diagnostics: Vec::new(),
    }
}

fn trace_context(
    current_task_revision: &str,
    current_code_revision: &str,
    push_commit: &str,
    rewrites: Vec<RewritePair>,
) -> FabricTraceContext {
    FabricTraceContext {
        current_task_revision: Some(current_task_revision.to_string()),
        current_code_revision: Some(current_code_revision.to_string()),
        confirmed_push: Some(confirmed_push(push_commit, Some("HDB-1"))),
        rewrites,
    }
}

fn trace_publication(
    outcome: FabricReportOutcome,
    availability: FabricAvailability,
    reason: Option<&str>,
    publication_id: &str,
    run_id: &str,
) -> (FabricPublicationRef, hodei_boards_core::EvidenceRecord) {
    let reference = FabricPublicationRef {
        fact_identity: FabricFactIdentity {
            origin_key: "producer:prod-1".to_string(),
            sequence: 5,
        },
        producer_run_id: Some("prod-1".to_string()),
        name: "summary".to_string(),
        outcome,
        stage_id: Some("stage-1".to_string()),
        reason: reason.map(str::to_string),
        publication_id: Some(FabricIdentity {
            kind: FabricIdentityKind::PublicationId,
            value: publication_id.to_string(),
        }),
        bundle_format: Some("html".to_string()),
        entry_points: vec!["index.html".to_string()],
        members: vec![FabricMemberRef {
            rel_path: "index.html".to_string(),
            sha256: FabricIdentity {
                kind: FabricIdentityKind::Sha256,
                value: REVISION.to_string(),
            },
            size_bytes: 10,
            capture_id: None,
            custody_matched: Some(true),
        }],
        availability,
        limitations: vec!["report-published-declares-not-proves".to_string()],
        accredits_criterion: false,
    };
    let record = reference.to_evidence_record(
        run_id,
        "HDB-1",
        Some("home-repo".to_string()),
        Some(REVISION.to_string()),
        &criterion_identity("Criterion holds"),
        "Criterion holds",
        NOW,
    );
    (reference, record)
}

/// Issued + registered + linked projection with a held status
/// and one publication leg, mutated from the real stored
/// projection so the pure trace builder consumes the same
/// shapes the service produces.
async fn base_projection(
    executions: &ExecutionService,
    fabric: &FabricService,
    request_id: &str,
    task_revision: Option<&str>,
    run_id: &str,
    execution_state: &str,
    publication: (FabricPublicationRef, hodei_boards_core::EvidenceRecord),
) -> hodei_boards::fabric_adapter::FabricProjection {
    let mut request = sample_request(request_id, ExecutionRoute::ExternalRunner);
    if let Some(revision) = task_revision {
        request.task_revision = revision.to_string();
    }
    issued(executions, &request).await;
    fabric.register(request_id).await.expect("register");
    fabric
        .link_run(request_id, run_id, "observed")
        .await
        .expect("link");
    let mut projection = fabric.projection(request_id).await.expect("projection");
    projection.status = Some(FabricRunStatusSnapshot {
        run_id: run_id.to_string(),
        revision: "f5.abc123".to_string(),
        display_name: "Run".to_string(),
        pipeline_key: "pipe-1".to_string(),
        state: execution_state.to_string(),
        coverage: FabricStatusCoverage {
            observed_through: 5,
            uncovered_through: None,
            stream_ended: true,
            complete: true,
        },
        phase: None,
        worker: None,
        producer: Some("prod-1".to_string()),
    });
    projection.publications = vec![publication.0];
    projection.publication_evidence = vec![publication.1];
    projection
}

#[tokio::test]
async fn trace_follows_criterion_revision_execution_and_artifact_references() {
    let (executions, _store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-trace1", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric.register("exec-trace1").await.expect("register");
    fabric
        .link_run("exec-trace1", "run-1", "observed")
        .await
        .expect("link");
    // Controlled-environment result: hermetic fixture driver
    // plus full custody, replayed through the real service.
    let driver = JsonFixtureFabricDriver::from_json(&fixture_value(None)).expect("driver");
    fabric
        .observe_all("exec-trace1", &driver, 10, 10)
        .await
        .expect("observe all");
    fabric
        .refresh_status("exec-trace1", &driver)
        .await
        .expect("status");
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
        .refresh_custody("exec-trace1", &full_driver)
        .await
        .expect("custody");

    let context = trace_context(REVISION, COMMIT_A, COMMIT_A, Vec::new());
    // `trace` takes no driver: composing the chain cannot
    // consult Fabric again, let alone download artifacts.
    let calls_before = full_driver.calls().await.len() + driver.calls().await.len();
    let trace = fabric.trace("exec-trace1", &context).await.expect("trace");
    let calls_after = full_driver.calls().await.len() + driver.calls().await.len();
    assert_eq!(calls_before, calls_after);
    for call in driver
        .calls()
        .await
        .iter()
        .chain(full_driver.calls().await.iter())
    {
        assert!(!call.contains("Artifact"), "{call}");
        assert!(!call.contains("Download"), "{call}");
    }

    // Criterion leg.
    assert_eq!(trace.task_id, "HDB-1");
    assert_eq!(trace.criterion_hash, criterion_identity("Criterion holds"));
    assert_eq!(trace.criterion_text, "Criterion holds");
    // Revision legs: task revision from the mapping, code
    // revision from the GIT3 confirmed push.
    assert_eq!(trace.task_revision, REVISION);
    assert_eq!(trace.confirmed_commit.as_deref(), Some(COMMIT_A));
    assert_eq!(trace.confirmed_ref.as_deref(), Some("refs/heads/main"));
    assert_eq!(trace.push_state.as_deref(), Some("confirmed"));
    assert_eq!(trace.superseded_by, None);
    // Execution leg.
    assert_eq!(trace.request_id, "exec-trace1");
    assert_eq!(trace.fabric_run_id.as_deref(), Some("run-1"));
    assert_eq!(trace.execution_state.as_deref(), Some("running"));
    assert_eq!(trace.status_revision.as_deref(), Some("f5.abc123"));
    // Artifact leg: references only, custody-sealed, with its
    // AG-03 evidence record enriched to the confirmed commit.
    assert_eq!(trace.publications.len(), 1);
    let publication = &trace.publications[0];
    assert_eq!(publication.publication_id.as_deref(), Some("pub-1"));
    assert_eq!(publication.outcome, "published");
    assert_eq!(publication.availability, "custody-sealed");
    assert!(!publication.accredits_criterion);
    assert_eq!(publication.members.len(), 2);
    assert_eq!(publication.members[0].rel_path, "index.html");
    assert_eq!(publication.members[0].sha256, REVISION);
    assert_eq!(publication.members[0].size_bytes, 10);
    assert_eq!(publication.members[1].rel_path, "data.json");
    assert_eq!(publication.members[1].sha256, SHA_B);
    let record = &publication.evidence_record;
    assert!(record.id.starts_with("fabric-pub-"), "{}", record.id);
    assert_eq!(
        record.artifacts,
        vec!["fabric-run:run-1/publication:pub-1".to_string()]
    );
    assert_eq!(record.code_revision.as_deref(), Some(COMMIT_A));
    assert_eq!(record.task_revision.as_deref(), Some(REVISION));
    assert_eq!(record.result.map(|result| result.as_str()), Some("not-run"));
    // GIT4 composition over the enriched record: a captured
    // rewrite superseding COMMIT_A makes its rewrite status
    // superseded, exactly as evidence freshness derives.
    let rewrites = vec![RewritePair {
        old_commit: COMMIT_A.to_string(),
        new_commit: COMMIT_B.to_string(),
    }];
    assert!(evidence_rewrite_status(record, &rewrites).is_superseded());
    // Currency and non-acceptance.
    assert!(trace.speaks_for_current_revision);
    assert!(trace.reasons.is_empty(), "{:?}", trace.reasons);
    assert!(!trace.accredits_criterion);
    assert!(!trace.task_accepted);
    assert!(trace.acceptance_note.contains("never-accepts"));
    let derived = hodei_boards_core::derive_support_state(record, true, |_| {
        hodei_boards_core::ArtifactState::Available
    });
    assert_ne!(derived.as_str(), "verified");
    assert!(!derived.fulfills());
}

#[tokio::test]
async fn duplicate_and_late_results_never_replace_current_evidence() {
    let (executions, _store, fabric) = services();
    let current_projection = base_projection(
        &executions,
        &fabric,
        "exec-cur",
        None,
        "run-1",
        "succeeded",
        trace_publication(
            FabricReportOutcome::Published,
            FabricAvailability::CustodySealed,
            None,
            "pub-1",
            "run-1",
        ),
    )
    .await;
    let old_revision = old_task_revision();
    let late_projection = base_projection(
        &executions,
        &fabric,
        "exec-late",
        Some(&old_revision),
        "run-0",
        "succeeded",
        trace_publication(
            FabricReportOutcome::Published,
            FabricAvailability::CustodySealed,
            None,
            "pub-0",
            "run-0",
        ),
    )
    .await;

    let current_context = trace_context(REVISION, COMMIT_A, COMMIT_A, Vec::new());
    let late_context = trace_context(&old_revision, COMMIT_OLD, COMMIT_OLD, Vec::new());
    let current = build_fabric_trace(&current_projection, &current_context).expect("current");
    let late = build_fabric_trace(&late_projection, &late_context).expect("late");
    // Rebuilding the same trace is exact: duplication at the
    // source composes to the same references, never new ones.
    assert_eq!(
        build_fabric_trace(&current_projection, &current_context).expect("again"),
        current
    );
    assert!(current.speaks_for_current_revision);
    // Built under its own contemporaneous context the late
    // trace spoke for its revision then; lateness is judged
    // by the repeat view under the current context below.
    assert!(late.speaks_for_current_revision);
    assert_eq!(late.confirmed_commit.as_deref(), Some(COMMIT_OLD));
    assert_eq!(late.task_revision, old_revision);

    // Late first, then current twice: the duplicate collapses
    // and the current trace is still the selected one.
    let view = build_fabric_repeat_view(
        &[late.clone(), current.clone(), current.clone()],
        &current_context,
    );
    assert_eq!(view.duplicates_collapsed, 1);
    assert_eq!(view.current.len(), 1);
    assert_eq!(view.current[0].request_id, "exec-cur");
    assert!(view.repeat_needed.is_empty());
    assert_eq!(view.history.len(), 1);
    assert_eq!(view.history[0].request_id, "exec-late");
    assert!(!view.history[0].speaks_for_current_revision);
    assert!(view.history[0]
        .reasons
        .iter()
        .any(|reason| reason == "stale-task-revision"));
    assert_eq!(
        view.history[0].publications[0].publication_id.as_deref(),
        Some("pub-0")
    );

    // Current first, late last: arrival order never lets the
    // late result substitute the current evidence either.
    let reversed = build_fabric_repeat_view(&[current, late], &current_context);
    assert_eq!(reversed.current.len(), 1);
    assert_eq!(reversed.current[0].request_id, "exec-cur");
    assert_eq!(reversed.duplicates_collapsed, 0);
    assert!(reversed.repeat_needed.is_empty());
}

#[tokio::test]
async fn failed_execution_preserves_its_specific_diagnostic() {
    let (executions, _store, fabric) = services();
    let reason = "stage-1 compile failed: E0425 cannot find value `mode` in scope";
    let projection = base_projection(
        &executions,
        &fabric,
        "exec-fail",
        None,
        "run-1",
        "failed",
        trace_publication(
            FabricReportOutcome::Failed,
            FabricAvailability::PublicationFailed,
            Some(reason),
            "pub-failed",
            "run-1",
        ),
    )
    .await;
    let context = trace_context(REVISION, COMMIT_A, COMMIT_A, Vec::new());
    let trace = build_fabric_trace(&projection, &context).expect("trace");
    assert_eq!(trace.execution_state.as_deref(), Some("failed"));
    assert!(!trace.speaks_for_current_revision);
    assert_eq!(trace.publications[0].outcome, "failed");
    assert_eq!(trace.publications[0].reason.as_deref(), Some(reason));
    // The specific diagnostic survives verbatim in both the
    // preserved diagnostics and the blocking reason — never
    // collapsed into a generic failure.
    assert!(trace.diagnostics.iter().any(|note| note == reason));
    assert!(
        trace
            .reasons
            .iter()
            .any(|blocking| blocking.contains("E0425")),
        "{:?}",
        trace.reasons
    );
    assert!(trace.publications[0]
        .evidence_record
        .note
        .as_ref()
        .expect("note")
        .contains("outcome=failed"));

    let view = build_fabric_repeat_view(&[trace], &context);
    assert!(view.current.is_empty());
    assert_eq!(view.repeat_needed.len(), 1);
    let entry = &view.repeat_needed[0];
    assert_eq!(entry.criterion_hash, criterion_identity("Criterion holds"));
    assert!(
        entry
            .reasons
            .iter()
            .any(|blocking| blocking.contains("E0425")),
        "{:?}",
        entry.reasons
    );
    assert!(entry
        .previous_references
        .iter()
        .any(|reference| reference == "fabric-run:run-1"));
    assert!(entry
        .previous_references
        .iter()
        .any(|reference| reference == "publication:pub-failed"));
}

#[tokio::test]
async fn green_run_never_accepts_and_change_names_what_to_repeat() {
    let (executions, _store, fabric) = services();
    let projection = base_projection(
        &executions,
        &fabric,
        "exec-green",
        None,
        "run-1",
        "succeeded",
        trace_publication(
            FabricReportOutcome::Published,
            FabricAvailability::CustodySealed,
            None,
            "pub-1",
            "run-1",
        ),
    )
    .await;
    let before = trace_context(REVISION, COMMIT_A, COMMIT_A, Vec::new());
    let green = build_fabric_trace(&projection, &before).expect("green trace");
    assert!(green.speaks_for_current_revision);
    // Green, sealed and current — and still not an acceptance:
    // the task is accepted only by a Boards criterion decision.
    assert!(!green.task_accepted);
    assert!(!green.accredits_criterion);
    assert!(!green.publications[0].accredits_criterion);
    assert!(green.acceptance_note.contains("Boards criterion decision"));
    let derived = hodei_boards_core::derive_support_state(
        &green.publications[0].evidence_record,
        true,
        |_| hodei_boards_core::ArtifactState::Available,
    );
    assert_ne!(derived.as_str(), "verified");
    assert!(!derived.fulfills());

    // After the change: COMMIT_A was rewritten to COMMIT_B and
    // B is the current confirmed commit. The same trace,
    // re-evaluated under the new context, no longer speaks for
    // current, and the repeat view names the criterion from
    // references alone — run, publication and member digest,
    // with no artifact bytes involved.
    let after = trace_context(
        REVISION,
        COMMIT_B,
        COMMIT_B,
        vec![RewritePair {
            old_commit: COMMIT_A.to_string(),
            new_commit: COMMIT_B.to_string(),
        }],
    );
    let view = build_fabric_repeat_view(&[green], &after);
    assert!(view.current.is_empty());
    assert_eq!(view.repeat_needed.len(), 1);
    let entry = &view.repeat_needed[0];
    assert_eq!(entry.task_id, "HDB-1");
    assert_eq!(entry.criterion_hash, criterion_identity("Criterion holds"));
    assert_eq!(entry.criterion_text, "Criterion holds");
    assert!(
        entry
            .reasons
            .iter()
            .any(|reason| *reason == format!("superseded-by-rewrite:{COMMIT_B}")),
        "{:?}",
        entry.reasons
    );
    assert!(
        entry
            .reasons
            .iter()
            .any(|reason| reason == "stale-code-revision"),
        "{:?}",
        entry.reasons
    );
    assert!(entry
        .previous_references
        .iter()
        .any(|reference| reference == "fabric-run:run-1"));
    assert!(entry
        .previous_references
        .iter()
        .any(|reference| reference == "publication:pub-1"));
    assert!(entry
        .previous_references
        .iter()
        .any(|reference| { *reference == format!("member:index.html@{REVISION}") }));
    assert_eq!(view.history.len(), 1);
    assert_eq!(view.history[0].superseded_by.as_deref(), Some(COMMIT_B));
    assert!(!view.history[0].speaks_for_current_revision);
    assert!(!view.history[0].task_accepted);
}

/// Adversarial deduplication (HDB-94 review): sharing request,
/// run and publication identities is not enough to collapse.
/// Only an exact re-delivery collapses; a differing snapshot —
/// outcome changed to failed, or only the execution state
/// changed to failed — is preserved with its diagnostic
/// consultable, and never replaces the current trace.
#[tokio::test]
async fn non_identical_snapshots_of_same_run_are_never_collapsed() {
    let (executions, _store, fabric) = services();
    let published_projection = base_projection(
        &executions,
        &fabric,
        "exec-dupkey",
        None,
        "run-1",
        "succeeded",
        trace_publication(
            FabricReportOutcome::Published,
            FabricAvailability::CustodySealed,
            None,
            "pub-1",
            "run-1",
        ),
    )
    .await;
    let context = trace_context(REVISION, COMMIT_A, COMMIT_A, Vec::new());
    let published = build_fabric_trace(&published_projection, &context).expect("published");
    assert!(published.speaks_for_current_revision);

    // Exact re-delivery still collapses to one.
    let exact = build_fabric_repeat_view(&[published.clone(), published.clone()], &context);
    assert_eq!(exact.duplicates_collapsed, 1);
    assert_eq!(exact.current.len(), 1);
    assert!(exact.history.is_empty());
    assert!(exact.repeat_needed.is_empty());

    // Same request/run/publication, outcome changed to failed
    // with its specific reason: not a duplicate. The published
    // snapshot stays current; the failed one stays retrievable
    // in history with its diagnostic intact.
    let reason = "stage-2 publish failed: E503 custody writer unavailable";
    let mut failed_outcome_projection = published_projection.clone();
    let (reference, record) = trace_publication(
        FabricReportOutcome::Failed,
        FabricAvailability::PublicationFailed,
        Some(reason),
        "pub-1",
        "run-1",
    );
    failed_outcome_projection.publications = vec![reference];
    failed_outcome_projection.publication_evidence = vec![record];
    let failed_outcome =
        build_fabric_trace(&failed_outcome_projection, &context).expect("failed outcome");
    let view = build_fabric_repeat_view(&[published.clone(), failed_outcome], &context);
    assert_eq!(view.duplicates_collapsed, 0);
    assert_eq!(view.current.len(), 1);
    assert_eq!(view.current[0].publications[0].outcome, "published");
    assert!(view.repeat_needed.is_empty());
    assert_eq!(view.history.len(), 1);
    let failed_history = &view.history[0];
    assert_eq!(failed_history.publications[0].outcome, "failed");
    assert_eq!(
        failed_history.publications[0].reason.as_deref(),
        Some(reason)
    );
    assert!(failed_history.diagnostics.iter().any(|note| note == reason));
    assert!(!failed_history.speaks_for_current_revision);

    // Same identities again, only the execution state changed
    // to failed (publication still published): still not a
    // duplicate, current stays the succeeded snapshot, and the
    // failed state with its diagnostic remains in history.
    let mut failed_state_projection = published_projection.clone();
    failed_state_projection
        .status
        .as_mut()
        .expect("status")
        .state = "failed".to_string();
    let failed_state =
        build_fabric_trace(&failed_state_projection, &context).expect("failed state");
    let view = build_fabric_repeat_view(&[published, failed_state], &context);
    assert_eq!(view.duplicates_collapsed, 0);
    assert_eq!(view.current.len(), 1);
    assert_eq!(
        view.current[0].execution_state.as_deref(),
        Some("succeeded")
    );
    assert_eq!(view.history.len(), 1);
    assert_eq!(view.history[0].execution_state.as_deref(), Some("failed"));
    assert!(view.history[0]
        .diagnostics
        .iter()
        .any(|note| note == "execution-state:failed"));
    assert!(view.history[0]
        .reasons
        .iter()
        .any(|reason| reason == "execution-failed:failed"));
    assert!(!view.history[0].speaks_for_current_revision);
    assert!(view.repeat_needed.is_empty());
}

/// HDB-148 pilot setup: owner issued, registered, linked to
/// run-1 and fully observed through the fixture driver, plus
/// two equivalent observers issued and registered.
async fn shared_run_setup() -> (
    Arc<ExecutionService>,
    Arc<SqliteOperationStore>,
    FabricService,
    JsonFixtureFabricDriver,
) {
    let (executions, store, fabric) = services();
    for id in ["exec-owner", "exec-observer", "exec-observer2"] {
        issued(
            &executions,
            &sample_request(id, ExecutionRoute::ExternalRunner),
        )
        .await;
        fabric.register(id).await.expect("register");
    }
    // The owner execution is started by Boards under the
    // fixture driver (accepted as run-1), so the journaled start
    // attempt persists the executed spec HDB-148 contrasts on.
    let mut value = fixture_value(None);
    value["start_reply"]["accepted_run_id"] = serde_json::json!("run-1");
    let driver = JsonFixtureFabricDriver::from_json(&value).expect("driver");
    let started = fabric
        .start_run("exec-owner", &allowed(), start_spec(), &driver)
        .await
        .expect("start owner");
    assert!(started.linked);
    assert_eq!(started.accepted_run_id.as_deref(), Some("run-1"));
    fabric
        .observe_all("exec-owner", &driver, 10, 10)
        .await
        .expect("observe owner");
    (executions, store, fabric, driver)
}

#[tokio::test]
async fn equivalent_observers_share_one_fabric_run_with_valid_receipt() {
    let (_executions, store, fabric, driver) = shared_run_setup().await;
    let spec = start_spec();
    let owner_key = fabric
        .validation_key("exec-owner", &spec)
        .await
        .expect("owner key");
    let observer_key = fabric
        .validation_key("exec-observer", &spec)
        .await
        .expect("observer key");
    assert_eq!(owner_key, observer_key);
    let calls_before = driver.calls().await;

    let report = fabric
        .share_run("exec-observer", "exec-owner", &spec)
        .await
        .expect("share");
    assert_eq!(report.mode, "fabric");
    assert_eq!(report.fabric_run_id, "run-1");
    assert_eq!(report.equivalence_key, owner_key);
    assert_eq!(report.executions_avoided, 1);
    assert!(!report.replayed);

    // The binding is a current journal receipt, payload-bound.
    let stored = store
        .operational_receipt("fabric-share:exec-observer:1")
        .await
        .expect("store")
        .expect("share receipt");
    assert_eq!(stored.kind, FABRIC_SHARE_KIND);
    assert_eq!(stored.payload_hash, payload_hash(stored.detail.as_bytes()));

    let owner_projection = fabric.projection("exec-owner").await.expect("owner");
    let observer_projection = fabric.projection("exec-observer").await.expect("observer");
    assert_eq!(observer_projection.mapping.request_id, "exec-observer");
    assert_eq!(observer_projection.fabric_run_id.as_deref(), Some("run-1"));
    assert_eq!(observer_projection.run_link_via.as_deref(), Some("shared"));
    assert_eq!(observer_projection.facts.len(), 5);
    assert_eq!(
        observer_projection.facts.len(),
        owner_projection.facts.len()
    );
    assert_eq!(observer_projection.publications.len(), 1);
    assert_eq!(observer_projection.publications[0].name, "summary");
    // The observer drove nothing: no new driver calls, and the
    // only start ever was the owner's executed spec (pipe-1).
    assert_eq!(driver.calls().await, calls_before);
    let starts = calls_before
        .iter()
        .filter(|call| call.starts_with("StartRun") || call.starts_with("StartReexecutableRun"))
        .count();
    assert_eq!(starts, 1);

    let trace = fabric
        .trace(
            "exec-observer",
            &trace_context(REVISION, COMMIT_A, COMMIT_A, Vec::new()),
        )
        .await
        .expect("trace");
    assert_eq!(trace.request_id, "exec-observer");
    assert_eq!(trace.fabric_run_id.as_deref(), Some("run-1"));
    assert_eq!(trace.publications.len(), 1);
    assert!(trace.speaks_for_current_revision);
    assert!(!trace.task_accepted);
    assert!(!trace.accredits_criterion);

    let replay = fabric
        .share_run("exec-observer", "exec-owner", &spec)
        .await
        .expect("replay");
    assert!(replay.replayed);
    assert_eq!(replay.executions_avoided, 1);
    assert!(store
        .operational_receipt("fabric-share:exec-observer:2")
        .await
        .expect("store")
        .is_none());
}

#[tokio::test]
async fn non_equivalent_requests_never_share() {
    let (executions, store, fabric) = services();
    let spec = start_spec();
    let owner = sample_request("exec-owner", ExecutionRoute::ExternalRunner);
    issued(&executions, &owner).await;
    fabric.register("exec-owner").await.expect("register owner");
    let owner_key = fabric
        .validation_key("exec-owner", &spec)
        .await
        .expect("owner key");

    // Pure key legs: revision, source (identity and service
    // source key), authorized identity and policy all move the key.
    let source = fabric.source_key().to_string();
    let base_mapping = FabricMapping::for_request(&owner, source.clone());
    let base_key = validation_equivalence_key(&base_mapping, &owner, Some(&spec));
    assert_eq!(base_key, owner_key);
    let mut by_revision = owner.clone();
    by_revision.task_revision = SHA_B.to_string();
    assert_ne!(
        validation_equivalence_key(
            &FabricMapping::for_request(&by_revision, source.clone()),
            &by_revision,
            Some(&spec)
        ),
        base_key
    );
    let mut by_source = owner.clone();
    by_source.identity.source_id = "other-repo".to_string();
    assert_ne!(
        validation_equivalence_key(
            &FabricMapping::for_request(&by_source, source.clone()),
            &by_source,
            Some(&spec)
        ),
        base_key
    );
    let other_source_mapping = FabricMapping::for_request(&owner, format!("{source}-other"));
    assert_ne!(
        validation_equivalence_key(&other_source_mapping, &owner, Some(&spec)),
        base_key
    );
    let mut by_requester = owner.clone();
    by_requester.requester.subject = "hrn:hodei:iam:global:acme:User/bob".to_string();
    assert_ne!(
        validation_equivalence_key(
            &FabricMapping::for_request(&by_requester, source.clone()),
            &by_requester,
            Some(&spec)
        ),
        base_key
    );
    let mut by_actor = owner.clone();
    by_actor.effective_actor.subject =
        "hrn:hodei:iam:global:acme:ServiceAccount/other-runner".to_string();
    assert_ne!(
        validation_equivalence_key(
            &FabricMapping::for_request(&by_actor, source.clone()),
            &by_actor,
            Some(&spec)
        ),
        base_key
    );
    let mut other_pipeline = start_spec();
    other_pipeline.pipeline_key = "pipe-2".to_string();
    assert_ne!(
        validation_equivalence_key(&base_mapping, &owner, Some(&other_pipeline)),
        base_key
    );
    let mut other_params = start_spec();
    other_params.parameters = vec![FabricRunParameter {
        name: "mode".to_string(),
        value: FabricParameterValue::Text {
            value: "strict".to_string(),
        },
    }];
    assert_ne!(
        validation_equivalence_key(&base_mapping, &owner, Some(&other_params)),
        base_key
    );

    // Service gate: revision, policy (destination) and authorized
    // identity differences refuse before any binding is written.
    let mut bad_revision = sample_request("exec-bad-revision", ExecutionRoute::ExternalRunner);
    bad_revision.task_revision = SHA_B.to_string();
    issued(&executions, &bad_revision).await;
    fabric
        .register("exec-bad-revision")
        .await
        .expect("register");
    assert_eq!(
        fabric
            .share_run("exec-bad-revision", "exec-owner", &spec)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-bad-revision".to_string(),
            owner_request_id: "exec-owner".to_string(),
        })
    );
    assert!(store
        .operational_receipt("fabric-share:exec-bad-revision:1")
        .await
        .expect("store")
        .is_none());
    assert_eq!(
        fabric
            .projection("exec-bad-revision")
            .await
            .expect("projection")
            .fabric_run_id,
        None
    );

    let mut bad_policy = sample_request("exec-bad-policy", ExecutionRoute::ExternalRunner);
    bad_policy.destination = "dest-2".to_string();
    issued(&executions, &bad_policy).await;
    fabric.register("exec-bad-policy").await.expect("register");
    assert_eq!(
        fabric
            .share_run("exec-bad-policy", "exec-owner", &spec)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-bad-policy".to_string(),
            owner_request_id: "exec-owner".to_string(),
        })
    );

    let mut bad_identity = sample_request("exec-bad-identity", ExecutionRoute::ExternalRunner);
    bad_identity.requester.subject = "hrn:hodei:iam:global:acme:User/bob".to_string();
    issued(&executions, &bad_identity).await;
    fabric
        .register("exec-bad-identity")
        .await
        .expect("register");
    assert_eq!(
        fabric
            .share_run("exec-bad-identity", "exec-owner", &spec)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-bad-identity".to_string(),
            owner_request_id: "exec-owner".to_string(),
        })
    );

    // Self-sharing is refused as a conflict, never a binding.
    assert_eq!(
        fabric.share_run("exec-owner", "exec-owner", &spec).await,
        Err(FabricServiceError::ShareConflict {
            request_id: "exec-owner".to_string(),
        })
    );
}

#[tokio::test]
async fn detaching_one_observer_leaves_the_other_and_the_run_intact() {
    let (_executions, _store, fabric, _driver) = shared_run_setup().await;
    let spec = start_spec();
    fabric
        .share_run("exec-observer", "exec-owner", &spec)
        .await
        .expect("share observer");
    fabric
        .share_run("exec-observer2", "exec-owner", &spec)
        .await
        .expect("share observer2");

    let detached = fabric.detach_share("exec-observer").await.expect("detach");
    assert_eq!(detached.state, "detached");
    assert_eq!(detached.owner_request_id, "exec-owner");
    assert_eq!(detached.fabric_run_id, "run-1");

    let cancelled = fabric.projection("exec-observer").await.expect("cancelled");
    assert_eq!(cancelled.fabric_run_id, None);
    assert!(cancelled.facts.is_empty());

    let surviving = fabric
        .projection("exec-observer2")
        .await
        .expect("surviving");
    assert_eq!(surviving.fabric_run_id.as_deref(), Some("run-1"));
    assert_eq!(surviving.facts.len(), 5);

    let owner = fabric.projection("exec-owner").await.expect("owner");
    assert_eq!(owner.fabric_run_id.as_deref(), Some("run-1"));
    assert_eq!(owner.facts.len(), 5);

    // Detaching again replays the detached binding; unknown has none.
    let again = fabric
        .detach_share("exec-observer")
        .await
        .expect("detach again");
    assert_eq!(again, detached);
    assert_eq!(
        fabric.detach_share("exec-unknown").await,
        Err(FabricServiceError::NotFound)
    );

    // A detached observer may attach again as a new version.
    let reshared = fabric
        .share_run("exec-observer", "exec-owner", &spec)
        .await
        .expect("reshare");
    assert!(!reshared.replayed);
    let restored = fabric.projection("exec-observer").await.expect("restored");
    assert_eq!(restored.fabric_run_id.as_deref(), Some("run-1"));
    assert_eq!(restored.facts.len(), 5);
}

#[tokio::test]
async fn local_shared_mode_executes_once_and_measures_avoided_work() {
    let (executions, _store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-local-owner", ExecutionRoute::ReferenceHarness),
    )
    .await;
    issued(
        &executions,
        &sample_request("exec-local-observer", ExecutionRoute::ReferenceHarness),
    )
    .await;
    issued(
        &executions,
        &sample_request("exec-local-observer2", ExecutionRoute::ReferenceHarness),
    )
    .await;
    let mut bad_revision = sample_request("exec-local-bad", ExecutionRoute::ReferenceHarness);
    bad_revision.task_revision = SHA_B.to_string();
    issued(&executions, &bad_revision).await;
    fabric.register("exec-local-owner").await.expect("register");
    fabric
        .register("exec-local-observer")
        .await
        .expect("register");
    fabric.register("exec-local-bad").await.expect("register");

    let mut executor = ReferenceExecutor::new();
    // A mismatch executes nothing at all.
    assert_eq!(
        fabric
            .run_local_shared(
                "exec-local-bad",
                "exec-local-owner",
                &mut executor,
                true,
                NOW
            )
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-local-bad".to_string(),
            owner_request_id: "exec-local-owner".to_string(),
        })
    );
    assert_eq!(executor.delivery_count("exec-local-owner"), 0);
    assert_eq!(executor.effect_count("exec-local-owner"), 0);
    // Self-sharing is refused before any execution.
    assert_eq!(
        fabric
            .run_local_shared(
                "exec-local-owner",
                "exec-local-owner",
                &mut executor,
                true,
                NOW
            )
            .await,
        Err(FabricServiceError::ShareConflict {
            request_id: "exec-local-owner".to_string(),
        })
    );
    assert_eq!(executor.delivery_count("exec-local-owner"), 0);

    let report = fabric
        .run_local_shared(
            "exec-local-observer",
            "exec-local-owner",
            &mut executor,
            true,
            NOW,
        )
        .await
        .expect("local share");
    assert_eq!(report.mode, "local");
    assert_eq!(report.executions_avoided, 1);
    assert!(!report.replayed);
    assert!(report.fabric_run_id.starts_with("run:reference:"));
    // Real counters: one execution in total; the observer was
    // never delivered, so two independent executions (one effect
    // each) collapse to one and the avoided work is exactly 1.
    assert_eq!(executor.effect_count("exec-local-owner"), 1);
    assert_eq!(executor.delivery_count("exec-local-owner"), 1);
    assert_eq!(executor.effect_count("exec-local-observer"), 0);
    assert_eq!(executor.delivery_count("exec-local-observer"), 0);

    let second = fabric
        .run_local_shared(
            "exec-local-observer2",
            "exec-local-owner",
            &mut executor,
            true,
            NOW,
        )
        .await
        .expect("second observer");
    assert_eq!(second.fabric_run_id, report.fabric_run_id);
    assert_eq!(second.executions_avoided, 1);
    assert_eq!(executor.effect_count("exec-local-owner"), 1);
    assert_eq!(executor.delivery_count("exec-local-owner"), 1);

    let replay = fabric
        .run_local_shared(
            "exec-local-observer",
            "exec-local-owner",
            &mut executor,
            true,
            NOW,
        )
        .await
        .expect("replay");
    assert!(replay.replayed);
    assert_eq!(executor.delivery_count("exec-local-owner"), 1);
    assert_eq!(executor.delivery_count("exec-local-observer"), 0);

    let projection = fabric
        .projection("exec-local-observer")
        .await
        .expect("observer projection");
    assert_eq!(
        projection.fabric_run_id.as_deref(),
        Some(report.fabric_run_id.as_str())
    );
    assert_eq!(projection.run_link_via.as_deref(), Some("shared"));
    assert!(projection.facts.is_empty());
    assert_eq!(projection.live_fabric_interop, "not-run");
}

/// B1 regression (HDB-148 review): the equivalence key must hash
/// the full delegation grant, not only its id. An observer whose
/// grant names a different delegator (Bob), a different expiry
/// and extra actions/resources must refuse, with no binding.
#[tokio::test]
async fn grant_content_moves_the_key_and_blocks_sharing() {
    let (executions, store, fabric, _driver) = shared_run_setup().await;
    let spec = start_spec();
    let owner = sample_request("exec-owner", ExecutionRoute::ExternalRunner);
    let source = fabric.source_key().to_string();
    let base_mapping = FabricMapping::for_request(&owner, source.clone());
    let base_key = validation_equivalence_key(&base_mapping, &owner, Some(&spec));

    let mutations: Vec<(&str, Box<dyn Fn(&mut DelegationGrant)>)> = vec![
        (
            "delegator",
            Box::new(|grant: &mut DelegationGrant| {
                grant.delegator_subject = "hrn:hodei:iam:global:acme:User/bob".to_string();
            }),
        ),
        (
            "expiry",
            Box::new(|grant: &mut DelegationGrant| {
                grant.expires_at_unix = NOW + 7200;
            }),
        ),
        (
            "actions",
            Box::new(|grant: &mut DelegationGrant| {
                grant.actions.push("extra-action".to_string());
            }),
        ),
        (
            "resources",
            Box::new(|grant: &mut DelegationGrant| {
                grant.resources.push("HDB-2".to_string());
            }),
        ),
        (
            "account",
            Box::new(|grant: &mut DelegationGrant| {
                grant.account = "other-acme".to_string();
                grant.executor_account = Some("other-acme".to_string());
                grant.delegator_account = Some("other-acme".to_string());
            }),
        ),
        (
            "executor",
            Box::new(|grant: &mut DelegationGrant| {
                grant.executor_subject =
                    "hrn:hodei:iam:global:acme:ServiceAccount/other-runner".to_string();
            }),
        ),
    ];
    for (label, mutate) in mutations {
        let mut changed = owner.clone();
        let grant = changed.delegation.as_mut().expect("grant");
        mutate(grant);
        let changed_key = validation_equivalence_key(
            &FabricMapping::for_request(&changed, source.clone()),
            &changed,
            Some(&spec),
        );
        assert_ne!(changed_key, base_key, "grant leg {label} must move the key");
    }

    // Service reproduction of the review probe: Bob delegator,
    // other expiry, extra actions/resources. Previously shared.
    let mut bob = sample_request("exec-bob-grant", ExecutionRoute::ExternalRunner);
    bob.delegation = bob.delegation.map(|mut grant| {
        grant.delegator_subject = "hrn:hodei:iam:global:acme:User/bob".to_string();
        grant.expires_at_unix = NOW + 7200;
        grant.actions.push("extra-action".to_string());
        grant.resources.push("HDB-2".to_string());
        grant
    });
    issued(&executions, &bob).await;
    fabric
        .register("exec-bob-grant")
        .await
        .expect("register bob");
    assert_eq!(
        fabric
            .share_run("exec-bob-grant", "exec-owner", &spec)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-bob-grant".to_string(),
            owner_request_id: "exec-owner".to_string(),
        })
    );
    assert!(store
        .operational_receipt("fabric-share:exec-bob-grant:1")
        .await
        .expect("store")
        .is_none());
    assert_eq!(
        fabric
            .projection("exec-bob-grant")
            .await
            .expect("projection")
            .fabric_run_id,
        None
    );
}

/// B2 regression (HDB-148 review): `share_run` must contrast the
/// observer spec against the spec persisted on the owner's
/// accepted start attempt. The probe shared pipe-1 execution
/// under pipe-999 + strict parameter + Tolerated; now refused.
#[tokio::test]
async fn share_run_contrasts_the_executed_spec() {
    let (_executions, store, fabric, driver) = shared_run_setup().await;
    let calls_before = driver.calls().await;
    let mut probe_spec = start_spec();
    probe_spec.pipeline_key = "pipe-999".to_string();
    probe_spec.parameters = vec![FabricRunParameter {
        name: "mode".to_string(),
        value: FabricParameterValue::Text {
            value: "strict".to_string(),
        },
    }];
    probe_spec.reexecution = FabricReexecution::Tolerated;
    assert_eq!(
        fabric
            .share_run("exec-observer", "exec-owner", &probe_spec)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-observer".to_string(),
            owner_request_id: "exec-owner".to_string(),
        })
    );
    assert!(store
        .operational_receipt("fabric-share:exec-observer:1")
        .await
        .expect("store")
        .is_none());
    assert_eq!(
        fabric
            .projection("exec-observer")
            .await
            .expect("projection")
            .fabric_run_id,
        None
    );
    // No new execution was started by the refused share.
    assert_eq!(driver.calls().await, calls_before);
    // The executed spec (pipe-1 as started) still shares.
    let report = fabric
        .share_run("exec-observer", "exec-owner", &start_spec())
        .await
        .expect("executed spec shares");
    assert_eq!(report.fabric_run_id, "run-1");
    assert_eq!(report.mode, "fabric");
}

/// M2 regression (HDB-148 review): a locally executed owner link
/// reached through `share_run` must refuse, never be relabelled
/// as a fabric binding; the local binding stays intact.
#[tokio::test]
async fn share_run_rejects_local_link_instead_of_mislabelling() {
    let (executions, store, fabric) = services();
    for id in ["exec-m2-owner", "exec-m2-observer", "exec-m2-late"] {
        issued(
            &executions,
            &sample_request(id, ExecutionRoute::ReferenceHarness),
        )
        .await;
        fabric.register(id).await.expect("register");
    }
    let mut executor = ReferenceExecutor::new();
    let local = fabric
        .run_local_shared(
            "exec-m2-observer",
            "exec-m2-owner",
            &mut executor,
            true,
            NOW,
        )
        .await
        .expect("local share");
    assert_eq!(local.mode, "local");

    assert_eq!(
        fabric
            .share_run("exec-m2-late", "exec-m2-owner", &start_spec())
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-m2-late".to_string(),
            owner_request_id: "exec-m2-owner".to_string(),
        })
    );
    assert!(store
        .operational_receipt("fabric-share:exec-m2-late:1")
        .await
        .expect("store")
        .is_none());
    let projection = fabric
        .projection("exec-m2-observer")
        .await
        .expect("local projection");
    assert_eq!(
        projection.fabric_run_id.as_deref(),
        Some(local.fabric_run_id.as_str())
    );
    assert_eq!(projection.run_link_via.as_deref(), Some("shared"));
}

/// M1 regression (HDB-148 review): a share receipt whose detail
/// no longer matches its payload hash is corrupt on read, so
/// projection refuses instead of resolving a tampered binding.
#[tokio::test]
async fn corrupt_share_receipt_is_refused_on_read() {
    let (_executions, store, fabric, _driver) = shared_run_setup().await;
    fabric
        .share_run("exec-observer", "exec-owner", &start_spec())
        .await
        .expect("share");
    // Journal a second version whose payload hash binds the
    // honest bytes while the detail carries tampered content.
    let honest = FabricShare {
        request_id: "exec-observer".to_string(),
        owner_request_id: "exec-owner".to_string(),
        equivalence_key: "tampered-key".to_string(),
        fabric_run_id: "run-1".to_string(),
        mode: "fabric".to_string(),
        state: "active".to_string(),
    };
    let honest_bytes = serde_json::to_vec(&honest).expect("honest share");
    let mut tampered = honest.clone();
    tampered.fabric_run_id = "run-evil".to_string();
    store
        .record_operational_receipt(OperationalReceiptInput {
            idempotency_key: "fabric-share:exec-observer:2".to_string(),
            source_key: fabric.source_key().to_string(),
            ref_name: "fabric-adapter:exec-observer".to_string(),
            kind: FABRIC_SHARE_KIND.to_string(),
            payload: honest_bytes,
            detail: serde_json::to_string(&tampered).expect("tampered share"),
        })
        .await
        .expect("record tampered version");
    let error = fabric
        .projection("exec-observer")
        .await
        .expect_err("corrupt share refused");
    assert!(matches!(error, FabricServiceError::Storage(_)), "{error:?}");
    assert!(matches!(
        fabric
            .share_run("exec-observer", "exec-owner", &start_spec())
            .await,
        Err(FabricServiceError::Storage(_))
    ));
}

/// B2 residual regression (HDB-148 re-review), fail-closed
/// variant: distinct accepted digests for one run are
/// contradictory evidence and share with nobody. Reproduces the
/// reviewer sequence with the public API — owner starts pipe-1
/// (run-1), then starts pipe-999 on the same request and the
/// driver returns run-1 again (same command identity, first
/// admitted run) — then asserts both directions plus the
/// legitimate same-spec retry control.
#[tokio::test]
async fn contradictory_accepted_specs_poison_sharing_fail_closed() {
    let (executions, store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-seq-owner", ExecutionRoute::ExternalRunner),
    )
    .await;
    issued(
        &executions,
        &sample_request("exec-seq-observer", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric.register("exec-seq-owner").await.expect("register");
    fabric
        .register("exec-seq-observer")
        .await
        .expect("register");

    let mut value = fixture_value(None);
    value["start_reply"]["accepted_run_id"] = serde_json::json!("run-1");
    let driver = JsonFixtureFabricDriver::from_json(&value).expect("driver");
    // First start: pipe-1 admits run-1 and is observed.
    let first = fabric
        .start_run("exec-seq-owner", &allowed(), start_spec(), &driver)
        .await
        .expect("start pipe-1");
    assert_eq!(first.accepted_run_id.as_deref(), Some("run-1"));
    assert!(first.linked);
    fabric
        .observe_all("exec-seq-owner", &driver, 10, 10)
        .await
        .expect("observe run-1");
    // Second start on the same request under pipe-999: the same
    // command identity returns the first admitted run again.
    let mut poisoned_spec = start_spec();
    poisoned_spec.pipeline_key = "pipe-999".to_string();
    let second = fabric
        .start_run("exec-seq-owner", &allowed(), poisoned_spec.clone(), &driver)
        .await
        .expect("start pipe-999");
    assert_eq!(second.accepted_run_id.as_deref(), Some("run-1"));
    assert_eq!(second.rpc, "StartRun");

    let owner_projection = fabric.projection("exec-seq-owner").await.expect("owner");
    assert_eq!(owner_projection.start_attempts.len(), 2);
    assert_eq!(
        owner_projection.start_attempts[0]
            .accepted_run_id
            .as_deref(),
        Some("run-1")
    );
    assert_eq!(
        owner_projection.start_attempts[1]
            .accepted_run_id
            .as_deref(),
        Some("run-1")
    );
    assert!(!owner_projection.start_attempts[0].spec_hash.is_empty());
    assert_ne!(
        owner_projection.start_attempts[0].spec_hash,
        owner_projection.start_attempts[1].spec_hash
    );

    // Direction 1: pipe-999 NEVER shares the run created by pipe-1.
    assert_eq!(
        fabric
            .share_run("exec-seq-observer", "exec-seq-owner", &poisoned_spec)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-seq-observer".to_string(),
            owner_request_id: "exec-seq-owner".to_string(),
        })
    );
    assert!(store
        .operational_receipt("fabric-share:exec-seq-observer:1")
        .await
        .expect("store")
        .is_none());
    // Direction 2 (declared fail-closed variant): contradictory
    // digests poison the evidence, so even pipe-1 refuses.
    assert_eq!(
        fabric
            .share_run("exec-seq-observer", "exec-seq-owner", &start_spec())
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-seq-observer".to_string(),
            owner_request_id: "exec-seq-owner".to_string(),
        })
    );
    assert!(store
        .operational_receipt("fabric-share:exec-seq-observer:1")
        .await
        .expect("store")
        .is_none());
    assert_eq!(
        fabric
            .projection("exec-seq-observer")
            .await
            .expect("projection")
            .fabric_run_id,
        None
    );

    // Control: a second start with the SAME spec is a legitimate
    // retry — digests agree and sharing works normally.
    let (executions2, _store2, fabric2) = services();
    issued(
        &executions2,
        &sample_request("exec-retry-owner", ExecutionRoute::ExternalRunner),
    )
    .await;
    issued(
        &executions2,
        &sample_request("exec-retry-observer", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric2
        .register("exec-retry-owner")
        .await
        .expect("register");
    fabric2
        .register("exec-retry-observer")
        .await
        .expect("register");
    let mut value2 = fixture_value(None);
    value2["start_reply"]["accepted_run_id"] = serde_json::json!("run-1");
    let driver2 = JsonFixtureFabricDriver::from_json(&value2).expect("driver2");
    for _ in 0..2 {
        let started = fabric2
            .start_run("exec-retry-owner", &allowed(), start_spec(), &driver2)
            .await
            .expect("retry start");
        assert_eq!(started.accepted_run_id.as_deref(), Some("run-1"));
    }
    let report = fabric2
        .share_run("exec-retry-observer", "exec-retry-owner", &start_spec())
        .await
        .expect("same-spec retry shares");
    assert_eq!(report.fabric_run_id, "run-1");
    assert_eq!(report.mode, "fabric");
    assert_eq!(report.executions_avoided, 1);
}

/// Journals one pre-pilot legacy start attempt exactly as the
/// old shape wrote it: payload-bound and honest, accepted for
/// run-1, but with no `specHash` field at all (read back as the
/// empty default). Used to simulate legacy records in place.
async fn inject_legacy_attempt(
    store: &SqliteOperationStore,
    fabric: &FabricService,
    owner: &str,
    version: u64,
) {
    let payload = serde_json::json!({
        "requestId": owner,
        "rpc": "StartRun",
        "commandId": "boards-fabric-cmd-legacy",
        "correlation": owner,
        "acceptedRunId": "run-1",
        "rejectedKind": null
    })
    .to_string();
    store
        .record_operational_receipt(OperationalReceiptInput {
            idempotency_key: format!("fabric-start:{owner}:{version}"),
            source_key: fabric.source_key().to_string(),
            ref_name: format!("fabric-adapter:{owner}"),
            kind: FABRIC_START_KIND.to_string(),
            payload: payload.as_bytes().to_vec(),
            detail: payload,
        })
        .await
        .expect("legacy attempt");
}

/// B2-VACIO regression (HDB-148 re-review): an accepted legacy
/// attempt with empty spec_hash naming the linked run poisons
/// contrast exactly like a contradictory digest, in either
/// order. The legacy attempt may have executed under another
/// pipeline, so no observer shares — neither the valid spec nor
/// any other — and no binding is written.
#[tokio::test]
async fn legacy_empty_spec_hash_poisons_sharing_in_both_orders() {
    // Direction A: empty first (legacy v1), valid public retry
    // after it returns run-1 again.
    let (executions, store, fabric) = services();
    issued(
        &executions,
        &sample_request("exec-legacy-owner", ExecutionRoute::ExternalRunner),
    )
    .await;
    issued(
        &executions,
        &sample_request("exec-legacy-observer", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric
        .register("exec-legacy-owner")
        .await
        .expect("register");
    fabric
        .register("exec-legacy-observer")
        .await
        .expect("register");
    inject_legacy_attempt(&store, &fabric, "exec-legacy-owner", 1).await;
    let mut value = fixture_value(None);
    value["start_reply"]["accepted_run_id"] = serde_json::json!("run-1");
    let driver = JsonFixtureFabricDriver::from_json(&value).expect("driver");
    let started = fabric
        .start_run("exec-legacy-owner", &allowed(), start_spec(), &driver)
        .await
        .expect("valid retry");
    assert_eq!(started.accepted_run_id.as_deref(), Some("run-1"));
    let owner_projection = fabric.projection("exec-legacy-owner").await.expect("owner");
    assert_eq!(owner_projection.start_attempts.len(), 2);
    assert!(owner_projection.start_attempts[0].spec_hash.is_empty());
    assert!(!owner_projection.start_attempts[1].spec_hash.is_empty());

    assert_eq!(
        fabric
            .share_run("exec-legacy-observer", "exec-legacy-owner", &start_spec())
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-legacy-observer".to_string(),
            owner_request_id: "exec-legacy-owner".to_string(),
        })
    );
    let mut other_spec = start_spec();
    other_spec.pipeline_key = "pipe-999".to_string();
    assert_eq!(
        fabric
            .share_run("exec-legacy-observer", "exec-legacy-owner", &other_spec)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-legacy-observer".to_string(),
            owner_request_id: "exec-legacy-owner".to_string(),
        })
    );
    assert!(store
        .operational_receipt("fabric-share:exec-legacy-observer:1")
        .await
        .expect("store")
        .is_none());
    assert_eq!(
        fabric
            .projection("exec-legacy-observer")
            .await
            .expect("projection")
            .fabric_run_id,
        None
    );

    // Direction B: valid first (public pipe-1 start), empty
    // legacy attempt journaled after it for the same run.
    let (executions2, store2, fabric2) = services();
    issued(
        &executions2,
        &sample_request("exec-legacy2-owner", ExecutionRoute::ExternalRunner),
    )
    .await;
    issued(
        &executions2,
        &sample_request("exec-legacy2-observer", ExecutionRoute::ExternalRunner),
    )
    .await;
    fabric2
        .register("exec-legacy2-owner")
        .await
        .expect("register");
    fabric2
        .register("exec-legacy2-observer")
        .await
        .expect("register");
    let mut value2 = fixture_value(None);
    value2["start_reply"]["accepted_run_id"] = serde_json::json!("run-1");
    let driver2 = JsonFixtureFabricDriver::from_json(&value2).expect("driver2");
    let started2 = fabric2
        .start_run("exec-legacy2-owner", &allowed(), start_spec(), &driver2)
        .await
        .expect("valid start");
    assert_eq!(started2.accepted_run_id.as_deref(), Some("run-1"));
    inject_legacy_attempt(&store2, &fabric2, "exec-legacy2-owner", 2).await;
    let owner_projection2 = fabric2
        .projection("exec-legacy2-owner")
        .await
        .expect("owner2");
    assert_eq!(owner_projection2.start_attempts.len(), 2);
    assert!(!owner_projection2.start_attempts[0].spec_hash.is_empty());
    assert!(owner_projection2.start_attempts[1].spec_hash.is_empty());

    assert_eq!(
        fabric2
            .share_run("exec-legacy2-observer", "exec-legacy2-owner", &start_spec())
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-legacy2-observer".to_string(),
            owner_request_id: "exec-legacy2-owner".to_string(),
        })
    );
    let mut other_spec2 = start_spec();
    other_spec2.pipeline_key = "pipe-999".to_string();
    assert_eq!(
        fabric2
            .share_run("exec-legacy2-observer", "exec-legacy2-owner", &other_spec2)
            .await,
        Err(FabricServiceError::NotEquivalent {
            observer_request_id: "exec-legacy2-observer".to_string(),
            owner_request_id: "exec-legacy2-owner".to_string(),
        })
    );
    assert!(store2
        .operational_receipt("fabric-share:exec-legacy2-observer:1")
        .await
        .expect("store")
        .is_none());
    assert_eq!(
        fabric2
            .projection("exec-legacy2-observer")
            .await
            .expect("projection")
            .fabric_run_id,
        None
    );
}
