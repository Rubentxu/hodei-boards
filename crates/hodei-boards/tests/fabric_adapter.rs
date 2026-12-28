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

#[path = "fabric_adapter/observation.rs"]
mod observation;

#[path = "fabric_adapter/publication.rs"]
mod publication;

#[path = "fabric_adapter/sharing.rs"]
mod sharing;
