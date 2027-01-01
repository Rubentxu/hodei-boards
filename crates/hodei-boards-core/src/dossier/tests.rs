use std::collections::BTreeSet;

use super::*;
use crate::claims::{ClaimRecord, VerifiedPrincipal, PRINCIPAL_LOCAL, PROVIDER_COMPATIBLE_FILE};
use crate::evidence::{
    build_report, CurrentCriterion, EvidenceRecord, ExecutionResult, KnowledgeClass, RecordKind,
    RecordOrigin, EVIDENCE_SCHEMA_VERSION,
};
use crate::execution::{
    CriterionBinding, ExecutionLimits, ExecutionRoute, ReferenceExecutor, EXECUTION_SCHEMA_VERSION,
};
use crate::extension::TaskIdentity;
use crate::merge::MergeChecklistItem;

const REV: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NOW: i64 = 1_900_000_100;

fn identity() -> TaskIdentity {
    TaskIdentity {
        account: "local".to_string(),
        source_id: "proj".to_string(),
        task_id: "TASK-1".to_string(),
        incarnation: Some("inc-1".to_string()),
    }
}

fn principal() -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: "alice".to_string(),
        kind: PRINCIPAL_LOCAL.to_string(),
        account: None,
    }
}

fn request(id: &str, text: &str) -> ExecutionRequest {
    ExecutionRequest {
        schema_version: EXECUTION_SCHEMA_VERSION.to_string(),
        request_id: id.to_string(),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        identity: identity(),
        task_revision: REV.to_string(),
        criterion: CriterionBinding {
            criterion_hash: criterion_identity(text),
            criterion_text: text.to_string(),
            criterion_index: Some(1),
        },
        requester: principal(),
        effective_actor: principal(),
        delegation: None,
        route: ExecutionRoute::ReferenceHarness,
        destination: "reference-harness".to_string(),
        limits: ExecutionLimits {
            max_deliveries: 5,
            deadline_unix: NOW + 3600,
        },
        work_order_ref: None,
        context_capsule_id: None,
        issued_at_unix: NOW - 100,
    }
}

fn support(id: &str, text: &str, recorded_at: i64) -> EvidenceRecord {
    EvidenceRecord {
        version: EVIDENCE_SCHEMA_VERSION,
        id: id.to_string(),
        kind: RecordKind::Support,
        task_id: "TASK-1".to_string(),
        source_id: None,
        task_revision: Some(REV.to_string()),
        criterion_hash: criterion_identity(text),
        criterion_text: text.to_string(),
        criterion_index: Some(1),
        code_revision: None,
        producer: "runner".to_string(),
        method: "cmd:true".to_string(),
        knowledge_class: KnowledgeClass::Observed,
        result: Some(ExecutionResult::Pass),
        verdict: None,
        command: Some("true".to_string()),
        exit_code: Some(0),
        duration_ms: None,
        output_digest: None,
        receipt_id: None,
        termination: None,
        artifacts: Vec::new(),
        references: Vec::new(),
        scope: None,
        policy: None,
        target_status: None,
        acceptor: None,
        canonical_receipt: None,
        origin: RecordOrigin::Local,
        recorded_at,
        note: None,
    }
}

fn base_input(status: &str, criteria_texts: &[&str], records: Vec<EvidenceRecord>) -> DossierInput {
    let current: Vec<CurrentCriterion> = criteria_texts
        .iter()
        .enumerate()
        .map(|(index, text)| CurrentCriterion {
            index: (index + 1) as u32,
            text: (*text).to_string(),
        })
        .collect();
    DossierInput {
        task: DossierTaskInput {
            identity: identity(),
            project_id: Some("proj".to_string()),
            title: "Work".to_string(),
            status: status.to_string(),
            file_revision: Some(REV.to_string()),
            terminal_status: Some("Done".to_string()),
            criteria: criteria_texts
                .iter()
                .enumerate()
                .map(|(index, text)| DossierCriterionInput {
                    index: (index + 1) as u32,
                    text: (*text).to_string(),
                    checked: false,
                })
                .collect(),
            created_date: "2026-01-01T00:00:00Z".to_string(),
            updated_date: None,
            dependencies: Vec::new(),
        },
        capsule: None,
        evidence: build_report(
            "TASK-1",
            Some(REV.to_string()),
            status,
            &current,
            &records,
            |_| crate::evidence::ArtifactState::Unavailable,
        ),
        evidence_known: true,
        executions: Vec::new(),
        executions_known: true,
        missing_request_count: 0,
        claim: None,
        claim_known: true,
        questions: Vec::new(),
        decisions: Vec::new(),
        decisions_known: true,
        external_findings: Vec::new(),
        external_findings_known: true,
        cost_access: CostAccessInput::default(),
        may_request: true,
        adapter_offers_delivery: true,
        now_unix: NOW,
    }
}

fn control_named<'a>(view: &'a DossierView, id: &str) -> &'a DossierControl {
    view.controls
        .iter()
        .find(|control| control.id == id)
        .unwrap_or_else(|| panic!("control {id} missing"))
}

#[test]
fn external_done_stays_visible_without_invented_approval() {
    let view = build_dossier(base_input("Done", &["Holds"], Vec::new()));
    assert_eq!(view.native.status, "Done");
    assert_eq!(view.native.status_class, NATIVE_COMPLETED);
    assert_eq!(view.native.source.file_revision.as_deref(), Some(REV));
    assert!(view.evidence.criteria[0].acceptances.is_empty());
    assert!(!view.criteria[0].fulfilled_by_verified_support);
    assert!(
        view.interventions
            .iter()
            .all(|entry| !entry.cause.contains("approve")),
        "no approval may be invented: {:?}",
        view.interventions
    );
    assert!(view.read_only_projection);
}

#[test]
fn renumber_keeps_fulfillment_edit_moves_to_history_without_accrediting() {
    let records = vec![support("ev-1", "Holds", NOW - 50)];
    let renumbered = build_dossier(base_input(
        "To Do",
        &["Inserted first", "Holds"],
        records.clone(),
    ));
    let kept = renumbered
        .criteria
        .iter()
        .find(|criterion| criterion.criterion_text == "Holds")
        .expect("kept group");
    assert_eq!(kept.current_index, Some(2));
    assert!(kept.fulfilled_by_verified_support);
    assert!(kept.gaps.is_empty());

    let edited = build_dossier(base_input("To Do", &["Holds!"], records));
    let current = &edited.criteria[0];
    assert!(!current.historical);
    assert!(!current.fulfilled_by_verified_support);
    assert_eq!(current.gaps[0].code, "missing");
    let historical = edited
        .criteria
        .iter()
        .find(|criterion| criterion.historical)
        .expect("historical group preserved");
    assert_eq!(historical.support_record_ids, vec!["ev-1".to_string()]);
    assert!(historical
        .gaps
        .iter()
        .any(|gap| gap.code == "stale" && gap.next_check.is_some()));
    assert!(edited
        .interventions
        .iter()
        .any(|entry| entry.kind == INTERVENTION_EVIDENCE_STALE));
    assert!(edited
        .interventions
        .iter()
        .any(|entry| entry.kind == INTERVENTION_EVIDENCE_PENDING));
}

#[test]
fn unknown_result_blocks_retry_and_dedupes_interventions() {
    let mut input = base_input("To Do", &["Holds"], Vec::new());
    let req = request("exec-unknown", "Holds");
    input.executions = vec![DossierExecutionInput {
        request: req,
        receipts: Vec::new(),
        delivery_attempts: 1,
        unknown_result: true,
    }];
    let first = build_dossier(input.clone());
    let second = build_dossier(input);
    assert_eq!(first.interventions, second.interventions);
    let ids: BTreeSet<&str> = first
        .interventions
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    assert_eq!(
        ids.len(),
        first.interventions.len(),
        "no duplicate tray entries"
    );
    let retry = control_named(&first, "retry");
    assert!(!retry.available);
    assert_eq!(retry.state, CONTROL_BLOCKED_UNKNOWN);
    assert!(retry
        .next_action
        .as_deref()
        .is_some_and(|next| next.contains("lookup")));
    assert_eq!(
        control_named(&first, "deliver").state,
        CONTROL_BLOCKED_UNKNOWN
    );
    assert!(first.handoff.unknown_result_request_ids == ["exec-unknown"]);
    assert!(first.handoff.reconcile_before_successor);
    assert!(!first.handoff.creates_reservation && !first.handoff.reexecutes_work);
    assert!(first
        .interventions
        .iter()
        .any(|entry| entry.kind == INTERVENTION_UNKNOWN_RESULT));
}

#[test]
fn phases_distinguish_solicitud_acuse_and_observed() {
    let req = request("exec-phase", "Holds");
    let mut harness = ReferenceExecutor::new();
    let minted = harness.consume(&req, false, 1, NOW - 90);
    let mut input = base_input("To Do", &["Holds"], Vec::new());
    input.executions = vec![DossierExecutionInput {
        request: req.clone(),
        receipts: minted
            .iter()
            .map(|receipt| DossierReceiptInput {
                receipt: receipt.clone(),
                verdict: "current".to_string(),
            })
            .collect(),
        delivery_attempts: 1,
        unknown_result: false,
    }];
    let view = build_dossier(input.clone());
    let observed = &view.observed.executions[0];
    assert_eq!(observed.phase, PHASE_OBSERVED_RESULT);
    assert_eq!(observed.receipts.len(), 2);
    assert!(observed.current_result_receipt_id.is_some());
    let candidate = view.criteria[0]
        .execution_candidate
        .as_ref()
        .expect("execution candidate");
    assert_eq!(candidate.origin, "execution-result");
    assert_eq!(candidate.request_id.as_deref(), Some("exec-phase"));

    input.executions[0].receipts.truncate(1);
    let admitted_only = build_dossier(input.clone());
    assert_eq!(
        admitted_only.observed.executions[0].phase,
        PHASE_ACKNOWLEDGED
    );
    input.executions[0].receipts.clear();
    input.executions[0].delivery_attempts = 0;
    let registered = build_dossier(input);
    assert_eq!(registered.observed.executions[0].phase, PHASE_REGISTERED);
    assert!(registered.handoff.pending_request_ids == ["exec-phase"]);
}

fn cost_receipt(
    request: &ExecutionRequest,
    sequence: u64,
    kind: crate::execution::ReceiptKind,
    issued_at_unix: i64,
) -> crate::execution::ExecutionReceipt {
    use crate::evidence::ExecutionResult as ExecOutcome;
    use crate::execution::{RunRef, EXECUTION_RECEIPT_SCHEMA_VERSION};
    ExecutionReceipt {
        schema_version: EXECUTION_RECEIPT_SCHEMA_VERSION.to_string(),
        receipt_id: format!("{}:receipt:{sequence}", request.request_id),
        request_id: request.request_id.clone(),
        sequence,
        kind,
        identity: request.identity.clone(),
        task_revision: request.task_revision.clone(),
        criterion_hash: request.criterion.criterion_hash.clone(),
        requester: request.requester.clone(),
        issuer: request.effective_actor.clone(),
        delegation: None,
        work_order_ref: None,
        run_ref: Some(RunRef {
            run_id: format!("run:{}", request.request_id),
            runtime: "reference-harness".to_string(),
        }),
        result: if kind == crate::execution::ReceiptKind::Result {
            Some(ExecOutcome::Pass)
        } else {
            None
        },
        reason: None,
        delivery_attempt: 1,
        issued_at_unix,
    }
}

fn cost_execution(
    id: &str,
    issued: i64,
    admitted_at: Option<i64>,
    result_at: Option<i64>,
) -> DossierExecutionInput {
    let mut req = request(id, "Holds");
    req.issued_at_unix = issued;
    let mut receipts = Vec::new();
    if let Some(at) = admitted_at {
        receipts.push(DossierReceiptInput {
            receipt: cost_receipt(&req, 1, crate::execution::ReceiptKind::Admitted, at),
            verdict: "current".to_string(),
        });
    }
    if let Some(at) = result_at {
        receipts.push(DossierReceiptInput {
            receipt: cost_receipt(
                &req,
                if admitted_at.is_some() { 2 } else { 1 },
                crate::execution::ReceiptKind::Result,
                at,
            ),
            verdict: "current".to_string(),
        });
    }
    DossierExecutionInput {
        request: req,
        receipts,
        delivery_attempts: 1,
        unknown_result: false,
    }
}

#[test]
fn operational_cost_distinguishes_wall_waiting_and_accumulated() {
    // AC2: two executions separated by a long idle gap.
    // A: issued 1000, admitted 1100 (wait 100), result 1130
    // (observed execution 30). B: issued 2000, admitted 2010
    // (wait 10), result 2060 (observed 50). Wall-clock spans
    // the 1000..2060 union (1060) and includes waits and the
    // inter-execution gap; accumulated observed work sums
    // only admitted-to-result spans (80); waiting sums only
    // request-to-first-receipt latencies (110). None of the
    // three may be presented as another.
    let mut input = base_input("To Do", &["Holds"], Vec::new());
    input.executions = vec![
        cost_execution("exec-a", 1000, Some(1100), Some(1130)),
        cost_execution("exec-b", 2000, Some(2010), Some(2060)),
    ];
    let view = build_dossier(input);
    let cost = &view.operational_cost;
    assert_eq!(cost.executions.status, "present");
    assert_eq!(cost.executions.execution_count, Some(2));
    assert_eq!(cost.executions.wall_clock_seconds.status, COST_KNOWN);
    assert_eq!(cost.executions.wall_clock_seconds.seconds, Some(1060));
    assert_eq!(cost.executions.waiting_seconds.metric.seconds, Some(110));
    assert_eq!(cost.executions.waiting_seconds.included, 2);
    assert_eq!(cost.executions.waiting_seconds.excluded, 0);
    assert_eq!(
        cost.executions.accumulated_observed_seconds.metric.seconds,
        Some(80)
    );
    assert_eq!(cost.executions.accumulated_observed_seconds.included, 2);
    let entry_a = &cost.executions.entries[0];
    assert_eq!(entry_a.waiting_seconds.seconds, Some(100));
    assert_eq!(entry_a.observed_execution_seconds.seconds, Some(30));
    assert_eq!(entry_a.wall_span_seconds.seconds, Some(130));
    // Recorded process duration is recorded by no source:
    // declared unknown, never the observed span re-labelled.
    assert_eq!(
        cost.executions.recorded_duration_seconds.status,
        COST_UNKNOWN
    );
    assert_eq!(cost.executions.recorded_duration_seconds.seconds, None);
    assert!(cost.executions.recorded_duration_seconds.cause.is_some());
    // Union wall-clock with no evidence records: executions
    // alone bound the union (evidence read and absent).
    assert_eq!(cost.wall_clock_seconds.seconds, Some(1060));
    assert!(!cost.creates_cost_ledger);
    assert_eq!(view.coverage.operational_cost_status, "present");
}

#[test]
fn operational_cost_unknown_is_never_zero_for_unrecorded_sources() {
    // AC1: stores read, nothing recorded anywhere. Every
    // time metric declares unknown with cause; none is a
    // borrowed zero. The only zeros are observed-absence
    // counts (Some(0) under an explicit absent status).
    let view = build_dossier(base_input("To Do", &["Holds"], Vec::new()));
    let cost = &view.operational_cost;
    assert_eq!(cost.executions.status, COST_ABSENT);
    assert_eq!(cost.executions.wall_clock_seconds.status, COST_UNKNOWN);
    assert_eq!(cost.executions.wall_clock_seconds.seconds, None);
    assert_eq!(cost.executions.waiting_seconds.metric.status, COST_UNKNOWN);
    assert_eq!(cost.executions.waiting_seconds.metric.seconds, None);
    assert_eq!(
        cost.executions.accumulated_observed_seconds.metric.seconds,
        None
    );
    assert_eq!(cost.evidence.status, COST_ABSENT);
    assert_eq!(cost.evidence.support_count, Some(0));
    assert_eq!(cost.evidence.wall_clock_seconds.status, COST_UNKNOWN);
    assert_eq!(cost.evidence.wall_clock_seconds.seconds, None);
    assert_eq!(cost.evidence.accumulated_seconds.status, COST_UNKNOWN);
    assert_eq!(cost.wall_clock_seconds.status, COST_UNKNOWN);
    assert_eq!(cost.wall_clock_seconds.seconds, None);
    assert_eq!(cost.operation_journal.status, COST_UNKNOWN);
    assert_eq!(cost.operation_journal.wall_clock_seconds.seconds, None);
    assert_eq!(cost.work_experience.status, COST_ABSENT);
    assert_eq!(cost.work_experience.held_seconds.status, COST_UNKNOWN);
    assert_eq!(cost.work_experience.held_seconds.seconds, None);
    let encoded = serde_json::to_value(cost).expect("cost encodes");
    assert_eq!(
        encoded["executions"]["wallClockSeconds"]["status"],
        "unknown"
    );
    assert!(encoded["executions"]["wallClockSeconds"]
        .get("seconds")
        .is_none());

    // Out-of-order issuer instants: negative waiting is
    // declared unknown, never clamped to zero (AC1).
    let mut input = base_input("To Do", &["Holds"], Vec::new());
    input.executions = vec![cost_execution("exec-neg", 1000, Some(900), Some(950))];
    let view = build_dossier(input);
    let entry = &view.operational_cost.executions.entries[0];
    assert_eq!(entry.waiting_seconds.status, COST_UNKNOWN);
    assert_eq!(entry.waiting_seconds.seconds, None);
    assert!(entry
        .waiting_seconds
        .cause
        .as_deref()
        .is_some_and(|cause| cause.contains("not clamped")));
    // Admitted-to-result stays bounded and positive here.
    assert_eq!(entry.observed_execution_seconds.seconds, Some(50));
}

#[test]
fn operational_cost_not_visible_and_unread_sources_leak_nothing() {
    // AC3: with the execution source withheld, its request
    // ids, receipt ids and instants never reach the cost
    // projection — only the not-visible declaration does.
    let mut input = base_input(
        "To Do",
        &["Holds"],
        vec![support("ev-cost", "Holds", NOW - 500)],
    );
    input.executions = vec![cost_execution("exec-secret", 1000, Some(1100), Some(1130))];
    input.cost_access.executions = CostSourceAccess::NotVisible;
    let view = build_dossier(input);
    let cost = &view.operational_cost;
    assert_eq!(cost.executions.status, COST_NOT_VISIBLE);
    assert_eq!(cost.executions.execution_count, None);
    assert!(cost.executions.entries.is_empty());
    assert_eq!(cost.executions.wall_clock_seconds.status, COST_NOT_VISIBLE);
    assert_eq!(cost.wall_clock_seconds.status, COST_UNKNOWN);
    let encoded = serde_json::to_string(&cost.executions).expect("encode executions cost");
    assert!(!encoded.contains("exec-secret"), "leaked: {encoded}");
    assert!(!encoded.contains("1130"), "leaked instant: {encoded}");
    // The authorized evidence source still projects.
    assert_eq!(cost.evidence.status, "present");
    assert_eq!(cost.evidence.support_count, Some(1));

    // Unread store (known == false) with data mistakenly
    // passed: the dimension declares unknown and the passed
    // identifiers still never reach the cost projection.
    let mut input = base_input("To Do", &["Holds"], Vec::new());
    input.executions = vec![cost_execution("exec-unread", 1000, Some(1100), Some(1130))];
    input.executions_known = false;
    let view = build_dossier(input);
    assert_eq!(view.operational_cost.executions.status, COST_UNKNOWN);
    assert!(view.operational_cost.executions.entries.is_empty());
    let encoded = serde_json::to_string(&view.operational_cost.executions).expect("encode unread");
    assert!(!encoded.contains("exec-unread"), "leaked: {encoded}");
}

#[test]
fn operational_cost_open_execution_has_age_not_a_duration() {
    // AC1/AC2: a registered-only execution has open age at
    // the observation instant, but waiting and observed
    // execution stay unknown (open-ended), never zero and
    // never the age re-labelled as a completed wait.
    let mut input = base_input("To Do", &["Holds"], Vec::new());
    input.executions = vec![cost_execution("exec-open", 1000, None, None)];
    let view = build_dossier(input);
    let entry = &view.operational_cost.executions.entries[0];
    assert_eq!(entry.waiting_seconds.status, COST_UNKNOWN);
    assert_eq!(entry.observed_execution_seconds.status, COST_UNKNOWN);
    assert_eq!(entry.wall_span_seconds.status, COST_UNKNOWN);
    assert_eq!(entry.open_age_seconds.seconds, Some(NOW - 1000));
    assert_eq!(
        view.operational_cost
            .executions
            .waiting_seconds
            .metric
            .status,
        COST_UNKNOWN
    );
    assert_eq!(view.operational_cost.executions.waiting_seconds.excluded, 1);
    // Evidence wall span from two recorded instants.
    let mut input = base_input(
        "To Do",
        &["Holds"],
        vec![
            support("ev-1", "Holds", NOW - 300),
            support("ev-2", "Holds", NOW - 100),
        ],
    );
    input.executions = Vec::new();
    let view = build_dossier(input);
    assert_eq!(view.operational_cost.evidence.status, "present");
    assert_eq!(view.operational_cost.evidence.support_count, Some(2));
    assert_eq!(
        view.operational_cost.evidence.wall_clock_seconds.seconds,
        Some(200)
    );
    assert_eq!(
        view.operational_cost.evidence.accumulated_seconds.status,
        COST_UNKNOWN
    );
    // Rebuilding over unchanged sources reproduces the
    // identical derivation; nothing accumulates (AC4).
    let again = build_dossier(base_input(
        "To Do",
        &["Holds"],
        vec![
            support("ev-1", "Holds", NOW - 300),
            support("ev-2", "Holds", NOW - 100),
        ],
    ));
    assert_eq!(view.operational_cost, again.operational_cost);
}

#[test]
fn foreign_execution_is_withheld_and_expired_lease_is_not_stopped() {
    let mut foreign = request("exec-foreign", "Holds");
    foreign.identity.account = "other-tenant".to_string();
    let mut input = base_input("To Do", &["Holds"], Vec::new());
    input.executions = vec![DossierExecutionInput {
        request: foreign,
        receipts: Vec::new(),
        delivery_attempts: 0,
        unknown_result: false,
    }];
    input.claim = Some(ClaimRecord {
        scope: "TASK-1".to_string(),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        status: "active".to_string(),
        holder_subject: Some("bob".to_string()),
        holder_kind: Some(PRINCIPAL_LOCAL.to_string()),
        holder_account: None,
        generation: 2,
        lease_expires_at_unix: NOW - 10,
        observed_revision: Some(REV.to_string()),
        quarantined: true,
        unresolved_operations: 1,
        session_id: None,
    });
    let view = build_dossier(input);
    assert!(view.observed.executions.is_empty());
    assert_eq!(view.coverage.withheld_executions, 1);
    let claim = view.observed.claim.as_ref().expect("claim ref");
    assert_eq!(claim.lease_state, "expired");
    assert!(claim.blocks_succession);
    assert!(view.handoff.succession_blocked);
    assert!(view
        .interventions
        .iter()
        .any(|entry| entry.cause_code == "claim-quarantined"));
    let rendered = format!("{:?}", view.observed.claim);
    assert!(!rendered.contains("stopped"));
}

fn finding(producer: &str, id: &str, status: &str) -> ExternalFindingInput {
    ExternalFindingInput {
        producer: producer.to_string(),
        finding_id: id.to_string(),
        anchor_file: Some("crates/x/src/lib.rs".to_string()),
        anchor_line: Some(42),
        anchor_symbol: Some("run_local".to_string()),
        anchor_hash: Some(
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_string(),
        ),
        status: status.to_string(),
        observed_at_unix: Some(NOW - 60),
        evidence_record_id: None,
    }
}

#[test]
fn external_findings_are_advisory_references_never_gates() {
    // AC1/AC2: open findings over a Done task change nothing
    // derived: no intervention, no gap, Done stays Done, and
    // producer/anchor/status survive verbatim.
    let mut input = base_input("Done", &["Holds"], Vec::new());
    input.external_findings = vec![
        finding("cognicode-guard", "fp-1", "observed"),
        finding("agentchanges", "n-01", "open"),
        finding("agentchanges", "n-01", "open"),
    ];
    let view = build_dossier(input);
    assert_eq!(view.native.status, "Done");
    assert_eq!(view.native.status_class, NATIVE_COMPLETED);
    assert_eq!(view.observed.external_findings.len(), 2);
    assert_eq!(view.coverage.external_findings_status, "present");
    for projected in &view.observed.external_findings {
        assert!(!projected.creates_task);
        assert!(!projected.blocks_closure);
        assert_eq!(projected.anchor_line, Some(42));
        assert_eq!(projected.anchor_symbol.as_deref(), Some("run_local"));
    }
    let guard = view
        .observed
        .external_findings
        .iter()
        .find(|entry| entry.producer == "cognicode-guard")
        .expect("guard finding projected");
    assert_eq!(guard.status, "observed");
    assert_eq!(guard.resolution, FINDING_RESOLUTION_EXTERNAL);
    assert!(guard.resolves_to.is_none());
    assert!(view
        .interventions
        .iter()
        .all(|entry| !entry.cause.contains("fp-1") && !entry.cause.contains("n-01")));
    assert!(view
        .chronology
        .iter()
        .any(|entry| { entry.kind == "external-finding" && entry.reference_id == "n-01" }));
    let serialized = serde_json::to_string(&view.observed.external_findings).unwrap();
    assert!(!serialized.contains("createsTask\":true"));
}

#[test]
fn external_finding_resolves_only_inside_the_evidence_plane() {
    // AC3: a finding naming a record of this dossier resolves
    // internally; an unknown record id stays external.
    let text = "Holds";
    let record = support("sup-ext", text, NOW - 10);
    let mut input = base_input("To Do", &[text], vec![record]);
    let mut internal = finding("independent-review", "rev-1", "open");
    internal.evidence_record_id = Some("sup-ext".to_string());
    let mut dangling = finding("independent-review", "rev-2", "open");
    dangling.evidence_record_id = Some("nope".to_string());
    input.external_findings = vec![internal, dangling];
    let view = build_dossier(input);
    let by_id = |id: &str| {
        view.observed
            .external_findings
            .iter()
            .find(|entry| entry.finding_id == id)
            .expect("finding projected")
    };
    assert_eq!(by_id("rev-1").resolution, FINDING_RESOLUTION_INTERNAL);
    assert_eq!(by_id("rev-1").resolves_to.as_deref(), Some("sup-ext"));
    assert_eq!(by_id("rev-2").resolution, FINDING_RESOLUTION_EXTERNAL);
    assert!(by_id("rev-2").resolves_to.is_none());
    // Rebuild over the same document reproduces the same ids.
    let mut again = base_input("To Do", &[text], Vec::new());
    again.external_findings = vec![finding("independent-review", "rev-1", "open")];
    let rebuilt = build_dossier(again);
    assert_eq!(
        rebuilt.observed.external_findings[0].reference_id,
        external_finding_reference_id(&finding("independent-review", "rev-1", "open"))
    );
}

#[test]
fn external_findings_coverage_distinguishes_unknown_from_absent() {
    let mut input = base_input("To Do", &["Holds"], Vec::new());
    input.external_findings_known = false;
    let unknown = build_dossier(input.clone());
    assert_eq!(unknown.coverage.external_findings_status, "unknown");
    assert!(unknown.observed.external_findings.is_empty());
    input.external_findings_known = true;
    let absent = build_dossier(input);
    assert_eq!(absent.coverage.external_findings_status, "absent");
}

#[test]
fn pause_cancel_adopt_never_offered_by_reference_base() {
    let view = build_dossier(base_input("To Do", &["Holds"], Vec::new()));
    for id in ["pause", "cancel", "adopt"] {
        let entry = control_named(&view, id);
        assert!(!entry.available, "{id} must stay unavailable");
        assert_eq!(entry.state, CONTROL_UNAVAILABLE);
    }
    assert!(control_named(&view, "request-execution").available);
    assert!(!control_named(&view, "orient").available);
}

fn failed_support(id: &str, text: &str) -> EvidenceRecord {
    let mut record = support(id, text, NOW - 10);
    record.result = Some(ExecutionResult::Fail);
    record.method = "cmd:make test".to_string();
    record.exit_code = Some(1);
    record
}

fn claim_ref(
    holder: &str,
    generation: u64,
    lease_state: &str,
    unresolved: u64,
    revision_moved: bool,
) -> DossierClaimRef {
    DossierClaimRef {
        holder_subject: Some(holder.to_string()),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        status: if lease_state == "released" {
            "released".to_string()
        } else {
            "active".to_string()
        },
        generation,
        lease_expires_at_unix: NOW + 3600,
        lease_state: lease_state.to_string(),
        blocks_succession: lease_state == "active" || unresolved > 0,
        unresolved_operations: unresolved,
        observed_revision: Some(REV.to_string()),
        revision_moved,
    }
}

#[test]
fn transfer_briefing_recovers_objective_decisions_pending_and_failed_tests() {
    let mut input = base_input(
        "In Progress",
        &["First holds", "Second renders"],
        vec![failed_support("ev-fail", "First holds")],
    );
    input.questions = vec![
        DossierQuestionInput {
            index: 1,
            created_date: "2026-01-01T00:00:00Z".to_string(),
            answered: true,
            decision_id: Some("decision-1".to_string()),
        },
        DossierQuestionInput {
            index: 2,
            created_date: "2026-01-02T00:00:00Z".to_string(),
            answered: false,
            decision_id: None,
        },
    ];
    input.decisions = vec![DossierDecisionInput {
        id: "decision-1".to_string(),
        title: "Store dates in UTC".to_string(),
        status: "accepted".to_string(),
        date: "2026-01-03".to_string(),
        source_index: Some(1),
    }];
    input.claim = Some(ClaimRecord {
        scope: "TASK-1".to_string(),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        status: "active".to_string(),
        holder_subject: Some("alice".to_string()),
        holder_kind: Some(PRINCIPAL_LOCAL.to_string()),
        holder_account: None,
        generation: 3,
        lease_expires_at_unix: NOW + 3600,
        observed_revision: Some(REV.to_string()),
        quarantined: false,
        unresolved_operations: 0,
        session_id: None,
    });
    let view = build_dossier(input);
    let briefing = build_transfer_briefing(&view);

    // Objective recovered from the native plane alone.
    assert_eq!(briefing.objective.task_id, "TASK-1");
    assert_eq!(briefing.objective.status, "In Progress");
    assert_eq!(briefing.objective.criteria.len(), 2);
    assert_eq!(briefing.objective.criteria[0].text, "First holds");
    // Linked decision and the still-open question survive.
    assert_eq!(briefing.decisions.len(), 1);
    assert_eq!(briefing.decisions[0].title, "Store dates in UTC");
    assert_eq!(briefing.open_questions.len(), 1);
    assert_eq!(briefing.open_questions[0].index, 2);
    // Pending: both criteria unfulfilled, interventions present.
    assert_eq!(briefing.unfulfilled_criteria.len(), 2);
    assert!(briefing.unfulfilled_criteria[0]
        .gaps
        .iter()
        .any(|gap| gap.code == "failed"));
    assert!(!briefing.pending_interventions.is_empty());
    // The failed test is named with its producer and method.
    assert_eq!(briefing.failed_tests.len(), 1);
    assert_eq!(briefing.failed_tests[0].record_id, "ev-fail");
    assert_eq!(briefing.failed_tests[0].result, "fail");
    assert_eq!(briefing.failed_tests[0].derived_state, "failed");
    assert_eq!(briefing.failed_tests[0].method, "cmd:make test");
    assert!(!briefing.failed_tests[0].historical);
    // The reservation is referenced, never transferred.
    assert_eq!(
        briefing.reservation.holder_subject.as_deref(),
        Some("alice")
    );
    assert_eq!(briefing.reservation.generation, Some(3));
    assert!(!briefing.reservation.transferred);
    assert!(briefing.reservation.requires_revalidation_before_effect);
    assert!(!briefing.creates_reservation && !briefing.reexecutes_work);
    assert!(briefing.read_only_projection);
    // No capsule was built: the confirmed point declares itself absent.
    assert!(briefing.checkpoint.capsule_id.is_none());
    assert_eq!(briefing.coverage.capsule_status, "unknown");
}

#[test]
fn adoption_revalidates_holder_lease_quarantine_and_revision() {
    let active = claim_ref("alice", 2, "active", 0, false);
    // No actor presented: nothing requested, nothing transferred.
    let none = assess_adoption(Some(&active), None);
    assert_eq!(none.verdict, ADOPTION_NOT_REQUESTED);
    assert!(!none.transferred && none.requires_revalidation_before_effect);
    // The recorded holder confirms; a successor is refused.
    let holder = assess_adoption(Some(&active), Some("alice"));
    assert_eq!(holder.verdict, ADOPTION_HOLDER_CONFIRMED);
    assert_eq!(holder.generation, Some(2));
    assert!(!holder.transferred);
    let successor = assess_adoption(Some(&active), Some("bob"));
    assert_eq!(successor.verdict, ADOPTION_REFUSED);
    assert_eq!(successor.reason.as_deref(), Some("wrong-holder"));
    assert_eq!(successor.holder_subject.as_deref(), Some("alice"));
    // An expired lease transfers nothing, not even to its holder.
    let expired = claim_ref("alice", 2, "expired", 0, false);
    let stale = assess_adoption(Some(&expired), Some("alice"));
    assert_eq!(stale.reason.as_deref(), Some("lease-expired"));
    assert_eq!(stale.holder_subject.as_deref(), Some("alice"));
    // Quarantine and a moved revision refuse even the holder.
    let quarantined = claim_ref("alice", 2, "active", 1, false);
    assert_eq!(
        assess_adoption(Some(&quarantined), Some("alice"))
            .reason
            .as_deref(),
        Some("quarantined")
    );
    let moved = claim_ref("alice", 2, "active", 0, true);
    assert_eq!(
        assess_adoption(Some(&moved), Some("alice"))
            .reason
            .as_deref(),
        Some("revision-moved")
    );
    // Released tombstone and absent record refuse adoption.
    let released = claim_ref("alice", 2, "released", 0, false);
    assert_eq!(
        assess_adoption(Some(&released), Some("alice"))
            .reason
            .as_deref(),
        Some("lease-released")
    );
    assert_eq!(
        assess_adoption(None, Some("alice")).reason.as_deref(),
        Some("no-holder")
    );
    assert_eq!(
        assess_adoption(Some(&active), Some(" ")).reason.as_deref(),
        Some("actor-required")
    );
}

#[test]
fn transfer_resume_without_capsule_declares_unknown_mode() {
    let mut input = base_input("To Do", &["Holds"], Vec::new());
    input.claim = Some(ClaimRecord {
        scope: "TASK-1".to_string(),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        status: "active".to_string(),
        holder_subject: Some("alice".to_string()),
        holder_kind: Some(PRINCIPAL_LOCAL.to_string()),
        holder_account: None,
        generation: 1,
        lease_expires_at_unix: NOW + 3600,
        observed_revision: Some(REV.to_string()),
        quarantined: false,
        unresolved_operations: 0,
        session_id: None,
    });
    let view = build_dossier(input);
    let resume = build_transfer_resume(&view, false, None, Some("bob"));
    assert_eq!(resume.mode, RESUME_MODE_UNKNOWN);
    assert!(resume.delta.is_none() && resume.resync.is_none());
    assert!(!resume.delta_omitted_by_budget);
    assert_eq!(resume.adoption.reason.as_deref(), Some("wrong-holder"));
    assert_eq!(resume.briefing.objective.title, "Work");
    // Classification without any capsule is unknown, never delta.
    let (mode, omitted) = classify_resume_mode(None, true);
    assert_eq!(mode, RESUME_MODE_UNKNOWN);
    assert!(!omitted);
}

fn push_ref(state: PushRefState, expected: &str, previous: &str) -> PushRefPublication {
    PushRefPublication {
        local_ref: "HEAD".to_string(),
        remote_ref: "refs/heads/feature/x".to_string(),
        expected_commit: expected.to_string(),
        previous_remote_commit: previous.to_string(),
        state,
        confirmed_by: None,
        provider_event_ids: Vec::new(),
        diagnostics: Vec::new(),
    }
}

#[test]
fn pre_push_refs_parse_real_and_flattened_forms() {
    let real = parse_pre_push_refs(
        "HEAD\tabc123\trefs/heads/feature/x\t0000000000000000000000000000000000000000\nrefs/heads/y\tdef456\trefs/heads/y\t999\n",
    );
    assert!(real.diagnostics.is_empty(), "{real:?}");
    assert_eq!(real.refs.len(), 2);
    assert_eq!(real.refs[0].remote_ref, "refs/heads/feature/x");
    assert_eq!(real.refs[0].local_commit, "abc123");
    assert_eq!(real.refs[1].previous_remote_commit, "999");

    let flat = parse_pre_push_refs(
        "HEAD abc123 refs/heads/feature/x 0000000000000000000000000000000000000000;refs/heads/y def456 refs/heads/y 999",
    );
    assert_eq!(flat.refs, real.refs);

    let malformed = parse_pre_push_refs("HEAD only-two-fields\nHEAD a refs/heads/z 0");
    assert_eq!(malformed.refs.len(), 1);
    assert_eq!(malformed.diagnostics.len(), 1);
}

#[test]
fn push_attempt_identity_converges_across_provenances() {
    let refs = vec![PushRefRequest {
        local_ref: "HEAD".to_string(),
        local_commit: "abc123".to_string(),
        remote_ref: "refs/heads/feature/x".to_string(),
        previous_remote_commit: "previous-sha".to_string(),
    }];
    let with_previous = push_attempt_id("locator-digest", &refs);
    let mut without_previous = refs.clone();
    without_previous[0].previous_remote_commit = String::new();
    without_previous[0].local_ref = "refs/heads/other".to_string();
    assert_eq!(
        with_previous,
        push_attempt_id("locator-digest", &without_previous)
    );
    assert_ne!(with_previous, push_attempt_id("other-locator", &refs));
}

#[test]
fn requested_push_starts_every_ref_requested() {
    let publication = requested_push_publication(
        Some("origin".to_string()),
        Some("file:///tmp/bare.git".to_string()),
        "locator-digest".to_string(),
        Some("feature/x".to_string()),
        Some("/wt".to_string()),
        Some("/clone/.git".to_string()),
        Some("digest-1".to_string()),
        vec![
            PushRefRequest {
                local_ref: "HEAD".to_string(),
                local_commit: "bbb".to_string(),
                remote_ref: "refs/heads/b".to_string(),
                previous_remote_commit: "000".to_string(),
            },
            PushRefRequest {
                local_ref: "HEAD".to_string(),
                local_commit: "aaa".to_string(),
                remote_ref: "refs/heads/a".to_string(),
                previous_remote_commit: "000".to_string(),
            },
        ],
    );
    assert_eq!(
        publication.state_of("refs/heads/a"),
        Some(PushRefState::Requested)
    );
    assert_eq!(
        publication.state_of("refs/heads/b"),
        Some(PushRefState::Requested)
    );
    assert_eq!(
        publication.refs[0].remote_ref, "refs/heads/a",
        "refs sorted by remote ref"
    );
}

#[test]
fn remote_observation_confirms_and_unchanged_proves_rejection() {
    let mut record = push_ref(PushRefState::Requested, "abc", "prev");
    assert!(transition_push_ref(
        &mut record,
        &PushEvidence::RemoteReferenceObserved {
            observed_commit: Some("abc".to_string()),
        }
    ));
    assert_eq!(record.state, PushRefState::Confirmed);
    assert_eq!(
        record.confirmed_by.as_deref(),
        Some(PUSH_CONFIRMED_BY_REMOTE_REFERENCE)
    );
    // Repeating the same observation is a no-op.
    assert!(!transition_push_ref(
        &mut record,
        &PushEvidence::RemoteReferenceObserved {
            observed_commit: Some("abc".to_string()),
        }
    ));

    let mut unchanged = push_ref(PushRefState::Requested, "abc", "prev");
    assert!(transition_push_ref(
        &mut unchanged,
        &PushEvidence::RemoteReferenceObserved {
            observed_commit: Some("prev".to_string()),
        }
    ));
    assert_eq!(unchanged.state, PushRefState::Rejected);
    // Positive proof later overrides the earlier inference.
    assert!(transition_push_ref(
        &mut unchanged,
        &PushEvidence::RemoteReferenceObserved {
            observed_commit: Some("abc".to_string()),
        }
    ));
    assert_eq!(unchanged.state, PushRefState::Confirmed);
}

#[test]
fn transport_failure_is_unknown_never_success() {
    let mut record = push_ref(PushRefState::Requested, "abc", "prev");
    assert!(transition_push_ref(
        &mut record,
        &PushEvidence::TransportFailure {
            detail: "timed out after 15s".to_string(),
        }
    ));
    assert_eq!(record.state, PushRefState::Unknown);
    // A later definitive query still reconciles the same record.
    assert!(transition_push_ref(
        &mut record,
        &PushEvidence::RemoteReferenceObserved {
            observed_commit: Some("abc".to_string()),
        }
    ));
    assert_eq!(record.state, PushRefState::Confirmed);
    // And a later transport failure never downgrades proof.
    assert!(!transition_push_ref(
        &mut record,
        &PushEvidence::TransportFailure {
            detail: "timed out".to_string(),
        }
    ));
    assert_eq!(record.state, PushRefState::Confirmed);
}

#[test]
fn provider_events_require_authentication_and_deduplicate() {
    let mut record = push_ref(PushRefState::Requested, "abc", "prev");
    assert!(!transition_push_ref(
        &mut record,
        &PushEvidence::ProviderPushEvent {
            event_id: "evt-1".to_string(),
            commit: "abc".to_string(),
            authenticated: false,
        }
    ));
    assert_eq!(record.state, PushRefState::Requested);
    assert!(record.provider_event_ids.is_empty());

    assert!(transition_push_ref(
        &mut record,
        &PushEvidence::ProviderPushEvent {
            event_id: "evt-1".to_string(),
            commit: "abc".to_string(),
            authenticated: true,
        }
    ));
    assert_eq!(record.state, PushRefState::Confirmed);
    assert_eq!(
        record.confirmed_by.as_deref(),
        Some(PUSH_CONFIRMED_BY_PROVIDER_EVENT)
    );

    // A repeated webhook delivery changes and records nothing.
    let diagnostics_before = record.diagnostics.len();
    assert!(!transition_push_ref(
        &mut record,
        &PushEvidence::ProviderPushEvent {
            event_id: "evt-1".to_string(),
            commit: "abc".to_string(),
            authenticated: true,
        }
    ));
    assert_eq!(record.provider_event_ids, vec!["evt-1".to_string()]);
    assert_eq!(record.diagnostics.len(), diagnostics_before);

    // A mismatched commit never confirms.
    let mut other = push_ref(PushRefState::Requested, "abc", "prev");
    assert!(!transition_push_ref(
        &mut other,
        &PushEvidence::ProviderPushEvent {
            event_id: "evt-2".to_string(),
            commit: "different".to_string(),
            authenticated: true,
        }
    ));
    assert_eq!(other.state, PushRefState::Requested);
}

#[test]
fn remote_rejection_is_distinct_from_unknown() {
    let mut record = push_ref(PushRefState::Requested, "abc", "prev");
    assert!(transition_push_ref(
        &mut record,
        &PushEvidence::RemoteRejection {
            detail: "non-fast-forward".to_string(),
        }
    ));
    assert_eq!(record.state, PushRefState::Rejected);
    assert_ne!(record.state.as_str(), PushRefState::Unknown.as_str());

    // Rejection never downgrades an already confirmed ref.
    let mut confirmed = push_ref(PushRefState::Confirmed, "abc", "prev");
    assert!(!transition_push_ref(
        &mut confirmed,
        &PushEvidence::RemoteRejection {
            detail: "late refusal".to_string(),
        }
    ));
    assert_eq!(confirmed.state, PushRefState::Confirmed);
}

#[test]
fn only_confirmed_refs_integrate_and_only_via_merge() {
    let mut requested = push_ref(PushRefState::Requested, "abc", "prev");
    assert!(!transition_push_ref(
        &mut requested,
        &PushEvidence::MergeObserved { integrated: true }
    ));
    assert_eq!(requested.state, PushRefState::Requested);

    let mut confirmed = push_ref(PushRefState::Confirmed, "abc", "prev");
    assert!(!transition_push_ref(
        &mut confirmed,
        &PushEvidence::MergeObserved { integrated: false }
    ));
    assert_eq!(confirmed.state, PushRefState::Confirmed);
    assert!(transition_push_ref(
        &mut confirmed,
        &PushEvidence::MergeObserved { integrated: true }
    ));
    assert_eq!(confirmed.state, PushRefState::Integrated);
}

#[test]
fn deletion_confirms_only_when_the_ref_is_absent() {
    let zero = "0".repeat(40);
    let mut still_present = push_ref(PushRefState::Requested, &zero, "prev");
    assert!(transition_push_ref(
        &mut still_present,
        &PushEvidence::RemoteReferenceObserved {
            observed_commit: Some("prev".to_string()),
        }
    ));
    assert_eq!(still_present.state, PushRefState::Rejected);
    let mut record = push_ref(PushRefState::Requested, &zero, "prev");
    assert!(transition_push_ref(
        &mut record,
        &PushEvidence::RemoteReferenceObserved {
            observed_commit: None,
        }
    ));
    assert_eq!(record.state, PushRefState::Confirmed);
}

fn history_operation(
    id: &str,
    sequence: u64,
    scope: &str,
    previous: Option<&str>,
    current: Option<&str>,
) -> HistoryOperationInput {
    HistoryOperationInput {
        operation_id: id.to_string(),
        receipt_id: Some(format!("rcpt-{id}")),
        sequence,
        scope: scope.to_string(),
        field: "acceptance_criteria".to_string(),
        revision_before: "rev-1".to_string(),
        revision_after: "rev-2".to_string(),
        previous_text: previous.map(str::to_string),
        current_text: current.map(str::to_string),
        previous_checked: previous.map(|_| false),
        current_checked: current.map(|_| true),
    }
}

#[test]
fn field_history_attributes_only_inside_authorized_scope() {
    let operations = vec![
        history_operation("op-in", 2, "acme/proj", Some("old text"), Some("new text")),
        history_operation(
            "op-out",
            1,
            "other/proj",
            Some("secret old"),
            Some("secret new"),
        ),
    ];
    let inside = build_field_history(&operations, &["acme/proj".to_string()])
        .expect("authorized session builds history");
    assert_eq!(inside.status, HISTORY_PRESENT);
    assert_eq!(inside.withheld_operations, 1);
    let hits = inside.entries_for_criterion_hash(&criterion_identity("new text"));
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].operation_id, "op-in");
    assert_eq!(hits[0].receipt_id.as_deref(), Some("rcpt-op-in"));
    assert_eq!(hits[0].revision_after, "rev-2");
    assert_eq!(
        hits[0].previous_criterion_hash.as_deref(),
        Some(criterion_identity("old text").as_str())
    );

    let outside = build_field_history(&operations, &["elsewhere".to_string()])
        .expect("foreign session builds an empty history");
    assert_eq!(outside.status, HISTORY_NOT_VISIBLE);
    assert!(outside.entries.is_empty());
    assert_eq!(outside.withheld_operations, 2);
    let encoded = serde_json::to_string(&outside).expect("encode history");
    for leaked in [
        "op-in",
        "op-out",
        "secret new",
        "new text",
        "rev-2",
        "rcpt-op-in",
    ] {
        assert!(!encoded.contains(leaked), "history leaked {leaked}");
    }
}

#[test]
fn field_history_empty_slice_is_absent_not_not_visible() {
    let history =
        build_field_history(&[], &["acme/proj".to_string()]).expect("empty slice builds history");
    assert_eq!(history.status, HISTORY_ABSENT);
    assert_eq!(history.withheld_operations, 0);
}

#[test]
fn field_history_invalid_input_is_typed_not_panicked() {
    let mut bad = history_operation("op-1", 1, "acme/proj", None, None);
    let error = build_field_history(std::slice::from_ref(&bad), &["acme/proj".to_string()])
        .expect_err("both texts absent is invalid");
    assert_eq!(error.code(), "INVALID_INPUT");
    bad.current_text = Some("text".to_string());
    bad.operation_id = " op-1".to_string();
    let error = build_field_history(std::slice::from_ref(&bad), &["acme/proj".to_string()])
        .expect_err("unclean operation id is invalid");
    assert_eq!(error, HistoryError::InvalidField("operationId"));
}

fn pending(id: &str, depends_on: &[&str]) -> PendingOperationInput {
    PendingOperationInput {
        operation_id: id.to_string(),
        depends_on: depends_on.iter().map(|dep| dep.to_string()).collect(),
    }
}

#[test]
fn batch_plan_publishes_only_selected_and_warns_on_missing_dependency() {
    let pending_set = vec![
        pending("op-a", &[]),
        pending("op-b", &["op-a"]),
        pending("op-c", &["op-b"]),
    ];
    let blocked =
        plan_operation_batch(&pending_set, &["op-c".to_string()], &[]).expect("plan builds");
    assert_eq!(blocked.status, BATCH_BLOCKED_MISSING_DEPENDENCY);
    assert!(!blocked.publishable);
    assert_eq!(
        blocked.missing_dependencies,
        vec![MissingDependency {
            operation_id: "op-c".to_string(),
            depends_on: "op-b".to_string(),
        }]
    );
    assert_eq!(
        apply_operation_batch_plan(&pending_set, &blocked),
        Err(HistoryError::NotPublishable)
    );

    let ready = plan_operation_batch(&pending_set, &["op-b".to_string(), "op-a".to_string()], &[])
        .expect("ready plan builds");
    assert!(ready.publishable);
    assert_eq!(ready.status, BATCH_READY);
    assert_eq!(
        ready
            .publish
            .iter()
            .map(|op| op.operation_id.as_str())
            .collect::<Vec<_>>(),
        vec!["op-a", "op-b"]
    );
    let (published, remaining) =
        apply_operation_batch_plan(&pending_set, &ready).expect("ready plan applies");
    assert_eq!(published, ready.publish);
    assert_eq!(remaining, vec![pending("op-c", &["op-b"])]);
    // The untouched pending set is not mutated by planning.
    assert_eq!(pending_set[2], pending("op-c", &["op-b"]));
}

#[test]
fn batch_plan_unknown_selection_and_cycle_fail_closed() {
    let pending_set = vec![pending("op-a", &["op-b"]), pending("op-b", &["op-a"])];
    let error = plan_operation_batch(&pending_set, &["op-x".to_string()], &[])
        .expect_err("unknown selection fails closed");
    assert_eq!(error, HistoryError::UnknownOperation("op-x".to_string()));

    let cyclic = plan_operation_batch(&pending_set, &["op-a".to_string(), "op-b".to_string()], &[])
        .expect("cyclic plan builds as blocked");
    assert_eq!(cyclic.status, BATCH_BLOCKED_DEPENDENCY_CYCLE);
    assert!(!cyclic.publishable);
    assert_eq!(cyclic.cycle_operation_ids, vec!["op-a", "op-b"]);

    // A dependency already published satisfies the lot.
    let satisfied = plan_operation_batch(
        &[pending("op-a", &["op-base"])],
        &["op-a".to_string()],
        &["op-base".to_string()],
    )
    .expect("published dependency satisfies the lot");
    assert!(satisfied.publishable);
}

fn merge_task(title: &str, criteria: &[(&str, bool)]) -> MergeTask {
    MergeTask {
        title: title.to_string(),
        acceptance_criteria: criteria
            .iter()
            .map(|(text, checked)| MergeChecklistItem {
                text: text.to_string(),
                checked: *checked,
            })
            .collect(),
        ..MergeTask::default()
    }
}

#[test]
fn draft_restore_recomputes_diff_and_conflicts_without_overwriting() {
    let base = merge_task("T", &[("A", false), ("B", false)]);
    let mut edited = base.clone();
    edited.acceptance_criteria[0].checked = true;
    let draft = save_recoverable_draft(
        "draft-1",
        "acme/proj",
        "rev-1",
        base.clone(),
        edited.clone(),
        NOW,
    )
    .expect("draft saves");

    // Clean restore at the same revision.
    let clean = restore_recoverable_draft(&draft, &base, "rev-1").expect("clean restore builds");
    assert_eq!(clean.status, DRAFT_RESTORE_CLEAN);
    assert!(
        clean
            .restored
            .expect("clean restore converges")
            .acceptance_criteria[0]
            .checked
    );
    assert!(!clean.overwrites_remote && !clean.overwrites_draft);

    // Remote moved and edited the same criterion the draft
    // checked: conflict, draft retained, remote untouched.
    let mut remote = base.clone();
    remote.acceptance_criteria[0].text = "A revised remotely".to_string();
    let conflicted =
        restore_recoverable_draft(&draft, &remote, "rev-2").expect("conflicted restore builds");
    assert_eq!(conflicted.status, DRAFT_RESTORE_CONFLICTS);
    assert!(conflicted.restored.is_none());
    assert_eq!(conflicted.conflicts.len(), 1);
    assert_eq!(conflicted.conflicts[0].field, "acceptance_criteria");
    assert_eq!(
        conflicted.conflicts[0].kind,
        crate::merge::MergeConflictKind::CriterionModified
    );
    assert_eq!(conflicted.retained_edited, edited);
    assert_eq!(draft.edited, edited);
    assert!(!conflicted.overwrites_remote && !conflicted.overwrites_draft);
    let criterion_diff = conflicted
        .diffs
        .iter()
        .find(|diff| diff.field == "acceptance_criteria")
        .expect("recalculated diff names the field");
    assert_eq!(criterion_diff.status, crate::merge::DiffStatus::Conflict);
    assert!(criterion_diff.merged.is_none());

    // Remote moved elsewhere only: rebase converges.
    let mut remote = base.clone();
    remote.title = "T remotely retitled".to_string();
    let rebased =
        restore_recoverable_draft(&draft, &remote, "rev-2").expect("rebased restore builds");
    assert_eq!(rebased.status, DRAFT_RESTORE_REBASED);
    let restored = rebased.restored.expect("rebased restore converges");
    assert_eq!(restored.title, "T remotely retitled");
    assert!(restored.acceptance_criteria[0].checked);
    assert!(rebased.conflicts.is_empty());
}

#[test]
fn draft_restore_rejects_tampered_digest() {
    let base = merge_task("T", &[("A", false)]);
    let mut draft = save_recoverable_draft(
        "draft-1",
        "acme/proj",
        "rev-1",
        base.clone(),
        base.clone(),
        NOW,
    )
    .expect("draft saves");
    draft.digest = "0".repeat(64);
    let error =
        restore_recoverable_draft(&draft, &base, "rev-2").expect_err("tampered draft is rejected");
    assert_eq!(error, HistoryError::InvalidField("digest"));
}

#[test]
fn chronology_and_interventions_keep_stable_order_over_stale_evidence() {
    // AC1 characterization (HDB-150): editing a criterion moves
    // its evidence to history without accrediting the new text;
    // rebuilding over unchanged sources reproduces the same
    // chronology order and intervention tray.
    let input = base_input(
        "To Do",
        &["Holds!"],
        vec![support("ev-1", "Holds", NOW - 50)],
    );
    let first = build_dossier(input.clone());
    let second = build_dossier(input);
    assert_eq!(first.chronology, second.chronology);
    assert_eq!(first.interventions, second.interventions);
    assert_eq!(first.criteria, second.criteria);
    let chronology_kinds: Vec<&str> = first
        .chronology
        .iter()
        .map(|entry| entry.kind.as_str())
        .collect();
    assert_eq!(chronology_kinds, ["task-revision", "evidence-record"]);
    assert_eq!(first.chronology[1].reference_id, "ev-1");
    let intervention_kinds: Vec<&str> = first
        .interventions
        .iter()
        .map(|entry| entry.kind.as_str())
        .collect();
    assert_eq!(
        intervention_kinds,
        [INTERVENTION_EVIDENCE_STALE, INTERVENTION_EVIDENCE_PENDING]
    );
    let historical = first
        .criteria
        .iter()
        .find(|criterion| criterion.historical)
        .expect("historical group preserved");
    assert!(!historical.fulfilled_by_verified_support);
    assert!(historical.gaps.iter().any(|gap| gap.code == "stale"));
}
