//! Intervention tray and adapter controls (HDB-150): material
//! causes with next actions, deduplicated by stable identity,
//! and the control declarations the observed state supports.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::execution::ExecutionRoute;

use super::{
    DossierClaimRef, DossierCriterion, DossierInput, DossierObservedExecution, PHASE_ACKNOWLEDGED,
    PHASE_REGISTERED, PHASE_REJECTED,
};

/// Intervention kinds by material cause.
pub const INTERVENTION_CONFLICT: &str = "conflict";

/// Intervention kind: current criterion evidence is pending.
pub const INTERVENTION_EVIDENCE_PENDING: &str = "evidence-pending";

/// Intervention kind: evidence no longer applies to current text.
pub const INTERVENTION_EVIDENCE_STALE: &str = "evidence-stale";

/// Intervention kind: an execution result is indeterminate.
pub const INTERVENTION_UNKNOWN_RESULT: &str = "unknown-result";

/// Intervention kind: an open task question awaits an answer.
pub const INTERVENTION_QUESTION_OPEN: &str = "question-open";

/// Control state: the operation is offered by adapter+permission.
pub const CONTROL_AVAILABLE: &str = "available";

/// Control state: not offered (adapter or permission), with reason.
pub const CONTROL_UNAVAILABLE: &str = "unavailable";

/// Control state: offered in general, blocked until reconciliation.
pub const CONTROL_BLOCKED_UNKNOWN: &str = "blocked-unknown-result";

/// One intervention-tray entry (AC3): a material cause with its
/// next action, linked to the existing resolution flow. Identity
/// digests cause + reference + observed revision, so the same
/// cause over the same revision never duplicates an entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierIntervention {
    /// Stable deduplication identity.
    pub id: String,
    /// `conflict`, `evidence-pending`, `evidence-stale`,
    /// `unknown-result` or `question-open`.
    pub kind: String,
    /// Stable cause code justifying the entry.
    pub cause_code: String,
    /// Plain cause statement derived from the observed state.
    pub cause: String,
    /// Concrete next action inside the linked existing flow.
    pub next_action: String,
    /// Existing resolution flow that owns the action.
    pub resolution_flow: String,
    /// Criterion identity concerned, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criterion_hash: Option<String>,
    /// Execution request concerned, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Evidence record concerned, when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_id: Option<String>,
    /// Observed revision the cause was derived over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Owning source service identifier.
    pub source: String,
}

/// One adapter control declaration (AC4). Unavailable controls
/// carry the honest reason; the dossier itself executes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierControl {
    /// `orient`, `request-execution`, `deliver`, `reconcile`,
    /// `retry`, `pause`, `cancel` or `adopt`.
    pub id: String,
    /// Whether adapter and permission offer the operation now.
    pub available: bool,
    /// `available`, `unavailable` or `blocked-unknown-result`.
    pub state: String,
    /// Plain reason, stated in every case.
    pub reason: String,
    /// Concrete next action when not directly available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_action: Option<String>,
}

/// Deduplication identity of one intervention: digest of kind,
/// cause code, reference, criterion and observed revision.
/// Rebuilding over unchanged sources reproduces the same id;
/// a material change (new revision, new record, new cause)
/// mints a different one (AC3).
#[must_use]
pub fn dossier_intervention_id(
    kind: &str,
    cause_code: &str,
    reference: &str,
    criterion_hash: Option<&str>,
    revision: Option<&str>,
) -> String {
    let seed = format!(
        "{kind}\n{cause_code}\n{reference}\n{}\n{}",
        criterion_hash.unwrap_or(""),
        revision.unwrap_or("")
    );
    format!(
        "int-{}",
        &crate::evidence::sha256_hex(seed.as_bytes())[..24]
    )
}

fn intervention_rank(kind: &str) -> u8 {
    match kind {
        INTERVENTION_CONFLICT => 0,
        INTERVENTION_UNKNOWN_RESULT => 1,
        INTERVENTION_EVIDENCE_STALE => 2,
        INTERVENTION_EVIDENCE_PENDING => 3,
        _ => 4,
    }
}

pub(super) fn build_interventions(
    input: &DossierInput,
    executions: &[DossierObservedExecution],
    claim: &Option<DossierClaimRef>,
    criteria: &[DossierCriterion],
) -> Vec<DossierIntervention> {
    let mut by_id: BTreeMap<String, DossierIntervention> = BTreeMap::new();
    let mut push = |entry: DossierIntervention| {
        by_id.entry(entry.id.clone()).or_insert(entry);
    };
    let file_revision = input.task.file_revision.as_deref();
    for execution in executions {
        if execution.unknown_result {
            push(DossierIntervention {
                id: dossier_intervention_id(
                    INTERVENTION_UNKNOWN_RESULT,
                    "result-indeterminate",
                    &execution.request_id,
                    Some(&execution.criterion_hash),
                    Some(&execution.task_revision),
                ),
                kind: INTERVENTION_UNKNOWN_RESULT.to_string(),
                cause_code: "result-indeterminate".to_string(),
                cause: format!(
                    "request {} was delivered but no receipt is observed; its result is indeterminate",
                    execution.request_id
                ),
                next_action: format!(
                    "reconcile {} through the consumer lookup before any re-emission; do not retry blindly",
                    execution.request_id
                ),
                resolution_flow: "task execution reconcile".to_string(),
                criterion_hash: Some(execution.criterion_hash.clone()),
                request_id: Some(execution.request_id.clone()),
                record_id: None,
                revision: Some(execution.task_revision.clone()),
                source: "execution-outbox".to_string(),
            });
        }
        if execution.phase == PHASE_REJECTED {
            let reason = execution
                .receipts
                .iter()
                .rev()
                .find(|receipt| receipt.kind == "rejected")
                .map(|receipt| receipt.receipt_id.clone())
                .unwrap_or_else(|| execution.request_id.clone());
            push(DossierIntervention {
                id: dossier_intervention_id(
                    INTERVENTION_CONFLICT,
                    "execution-rejected",
                    &execution.request_id,
                    Some(&execution.criterion_hash),
                    Some(&execution.task_revision),
                ),
                kind: INTERVENTION_CONFLICT.to_string(),
                cause_code: "execution-rejected".to_string(),
                cause: format!(
                    "the consumer rejected request {} (latest receipt {})",
                    execution.request_id, reason
                ),
                next_action: format!(
                    "read the rejection on request {}, correct the request or route, and issue a new request identity",
                    execution.request_id
                ),
                resolution_flow: "task execution state".to_string(),
                criterion_hash: Some(execution.criterion_hash.clone()),
                request_id: Some(execution.request_id.clone()),
                record_id: None,
                revision: Some(execution.task_revision.clone()),
                source: "execution-receipts".to_string(),
            });
        }
    }
    if input.claim_known {
        if let Some(claim) = claim {
            if claim.unresolved_operations > 0 {
                push(DossierIntervention {
                    id: dossier_intervention_id(
                        INTERVENTION_CONFLICT,
                        "claim-quarantined",
                        &input.task.identity.task_id,
                        None,
                        claim.observed_revision.as_deref().or(file_revision),
                    ),
                    kind: INTERVENTION_CONFLICT.to_string(),
                    cause_code: "claim-quarantined".to_string(),
                    cause: format!(
                        "claim generation {} keeps {} unresolved operation(s); succession stays blocked however much time passes",
                        claim.generation, claim.unresolved_operations
                    ),
                    next_action: format!(
                        "reconcile the unresolved operations of {} through the claim eligibility explanation before any successor",
                        input.task.identity.task_id
                    ),
                    resolution_flow: "task claim explain".to_string(),
                    criterion_hash: None,
                    request_id: None,
                    record_id: None,
                    revision: claim.observed_revision.clone().or_else(|| file_revision.map(str::to_string)),
                    source: "claims".to_string(),
                });
            }
            if claim.revision_moved {
                push(DossierIntervention {
                    id: dossier_intervention_id(
                        INTERVENTION_CONFLICT,
                        "claim-revision-moved",
                        &input.task.identity.task_id,
                        None,
                        claim.observed_revision.as_deref(),
                    ),
                    kind: INTERVENTION_CONFLICT.to_string(),
                    cause_code: "claim-revision-moved".to_string(),
                    cause: format!(
                        "the claim of {} was granted over a revision that no longer matches the current task file",
                        input.task.identity.task_id
                    ),
                    next_action: format!(
                        "refresh the revision of {} and re-explain eligibility before mutating under the claim",
                        input.task.identity.task_id
                    ),
                    resolution_flow: "task claim explain".to_string(),
                    criterion_hash: None,
                    request_id: None,
                    record_id: None,
                    revision: claim.observed_revision.clone(),
                    source: "claims".to_string(),
                });
            }
        }
    }
    if input.evidence_known {
        for criterion in criteria {
            if criterion.historical {
                if criterion.support_record_ids.is_empty() {
                    continue;
                }
                let latest = criterion.support_candidate.as_ref();
                let next_action = criterion
                    .gaps
                    .iter()
                    .find(|gap| gap.code == "stale")
                    .and_then(|gap| gap.next_check.clone())
                    .unwrap_or_else(|| {
                        "record new evidence against the current criterion text; history stays attached to its own hash".to_string()
                    });
                push(DossierIntervention {
                    id: dossier_intervention_id(
                        INTERVENTION_EVIDENCE_STALE,
                        "criterion-stale",
                        &criterion.criterion_hash,
                        Some(&criterion.criterion_hash),
                        latest.and_then(|candidate| candidate.task_revision.as_deref()).or(file_revision),
                    ),
                    kind: INTERVENTION_EVIDENCE_STALE.to_string(),
                    cause_code: "criterion-stale".to_string(),
                    cause: format!(
                        "evidence for historical criterion {} no longer applies to the current text and accredits nothing new",
                        criterion.criterion_hash
                    ),
                    next_action,
                    resolution_flow: "task evidence list".to_string(),
                    criterion_hash: Some(criterion.criterion_hash.clone()),
                    request_id: None,
                    record_id: latest.and_then(|candidate| candidate.record_id.clone()),
                    revision: latest
                        .and_then(|candidate| candidate.task_revision.clone())
                        .or_else(|| file_revision.map(str::to_string)),
                    source: "evidence-store".to_string(),
                });
            } else if !criterion.fulfilled_by_verified_support {
                let next_action = criterion
                    .gaps
                    .first()
                    .and_then(|gap| gap.next_check.clone())
                    .unwrap_or_else(|| {
                        "record support evidence through the existing evidence flow".to_string()
                    });
                push(DossierIntervention {
                    id: dossier_intervention_id(
                        INTERVENTION_EVIDENCE_PENDING,
                        "evidence-pending",
                        &criterion.criterion_hash,
                        Some(&criterion.criterion_hash),
                        file_revision,
                    ),
                    kind: INTERVENTION_EVIDENCE_PENDING.to_string(),
                    cause_code: "evidence-pending".to_string(),
                    cause: format!(
                        "criterion #{} ({}) has no verified support applying now",
                        criterion.current_index.unwrap_or(0),
                        criterion.criterion_hash
                    ),
                    next_action,
                    resolution_flow: "task evidence list".to_string(),
                    criterion_hash: Some(criterion.criterion_hash.clone()),
                    request_id: None,
                    record_id: criterion
                        .support_candidate
                        .as_ref()
                        .and_then(|candidate| candidate.record_id.clone()),
                    revision: file_revision.map(str::to_string),
                    source: "evidence-store".to_string(),
                });
            }
        }
    }
    for question in &input.questions {
        if question.answered {
            continue;
        }
        let reference_id = format!("{}#q{}", input.task.identity.task_id, question.index);
        push(DossierIntervention {
            id: dossier_intervention_id(
                INTERVENTION_QUESTION_OPEN,
                "question-open",
                &reference_id,
                None,
                file_revision,
            ),
            kind: INTERVENTION_QUESTION_OPEN.to_string(),
            cause_code: "question-open".to_string(),
            cause: format!(
                "question {} of {} has no recorded answer",
                question.index, input.task.identity.task_id
            ),
            next_action: format!(
                "answer question {} through the existing task question flow",
                question.index
            ),
            resolution_flow: "task answer".to_string(),
            criterion_hash: None,
            request_id: None,
            record_id: None,
            revision: file_revision.map(str::to_string),
            source: "native-task".to_string(),
        });
    }
    let mut interventions: Vec<DossierIntervention> = by_id.into_values().collect();
    interventions.sort_by(|left, right| {
        intervention_rank(&left.kind)
            .cmp(&intervention_rank(&right.kind))
            .then_with(|| left.cause_code.cmp(&right.cause_code))
            .then_with(|| left.id.cmp(&right.id))
    });
    interventions
}

fn control(
    id: &str,
    available: bool,
    state: &str,
    reason: String,
    next_action: Option<String>,
) -> DossierControl {
    DossierControl {
        id: id.to_string(),
        available,
        state: state.to_string(),
        reason,
        next_action,
    }
}

pub(super) fn build_controls(
    input: &DossierInput,
    executions: &[DossierObservedExecution],
) -> Vec<DossierControl> {
    let task_id = &input.task.identity.task_id;
    let unknown = executions
        .iter()
        .find(|execution| execution.unknown_result)
        .map(|execution| execution.request_id.clone());
    let has_pending_reference = executions.iter().any(|execution| {
        execution.route == ExecutionRoute::ReferenceHarness.as_str()
            && execution.phase == PHASE_REGISTERED
    });
    let has_retryable = executions.iter().any(|execution| {
        matches!(
            execution.phase.as_str(),
            PHASE_REGISTERED | PHASE_ACKNOWLEDGED
        ) && execution.delivery_attempts < execution.max_deliveries
    });
    let delivery_gate = if !input.may_request {
        Some(control(
            "deliver",
            false,
            CONTROL_UNAVAILABLE,
            "the caller profile does not permit delivery operations".to_string(),
            Some("open the dossier in a profile that permits execution delivery".to_string()),
        ))
    } else if !input.adapter_offers_delivery {
        Some(control(
            "deliver",
            false,
            CONTROL_UNAVAILABLE,
            "no delivery adapter is composed for this profile".to_string(),
            None,
        ))
    } else {
        None
    };
    let orient = if input.capsule.is_some() {
        control(
            "orient",
            true,
            CONTROL_AVAILABLE,
            "the shared AG-02 capsule is embedded verbatim in this dossier".to_string(),
            None,
        )
    } else {
        control(
            "orient",
            false,
            CONTROL_UNAVAILABLE,
            "no capsule was built for this request; context is never summarized independently"
                .to_string(),
            Some(format!(
                "build the context capsule for {task_id} in the same authorized context"
            )),
        )
    };
    let request_execution = if !input.may_request {
        control(
            "request-execution",
            false,
            CONTROL_UNAVAILABLE,
            "the caller profile does not permit emitting executions".to_string(),
            Some("open the dossier in a profile that permits execution requests".to_string()),
        )
    } else if input.task.criteria.is_empty() {
        control(
            "request-execution",
            false,
            CONTROL_UNAVAILABLE,
            "the task has no current criterion to bind a request to".to_string(),
            Some("add a criterion through the native task flow first".to_string()),
        )
    } else {
        control(
            "request-execution",
            true,
            CONTROL_AVAILABLE,
            "registering a typed execution request records the solicitud here; it executes nothing by itself"
                .to_string(),
            None,
        )
    };
    let deliver = match delivery_gate {
        Some(gate) => gate,
        None => {
            if let Some(request_id) = &unknown {
                control(
                    "deliver",
                    false,
                    CONTROL_BLOCKED_UNKNOWN,
                    "a delivered request has unknown result; delivery stays blocked until lookup reconciliation"
                        .to_string(),
                    Some(format!(
                        "reconcile {request_id} through the consumer lookup before any re-emission"
                    )),
                )
            } else if has_pending_reference {
                control(
                    "deliver",
                    true,
                    CONTROL_AVAILABLE,
                    "the reference consumer deduplicates by request identity; effects stay exactly-once inside it"
                        .to_string(),
                    None,
                )
            } else if executions.is_empty() {
                control(
                    "deliver",
                    false,
                    CONTROL_UNAVAILABLE,
                    "no registered request is pending delivery".to_string(),
                    Some("register an execution request first".to_string()),
                )
            } else {
                control(
                    "deliver",
                    false,
                    CONTROL_UNAVAILABLE,
                    "no pending reference-harness request is observed; other routes are not served by the reference consumer"
                        .to_string(),
                    None,
                )
            }
        }
    };
    let reconcile = if !input.may_request || !input.adapter_offers_delivery {
        control(
            "reconcile",
            false,
            CONTROL_UNAVAILABLE,
            "no reconciliation adapter is composed for this profile".to_string(),
            None,
        )
    } else if executions.is_empty() {
        control(
            "reconcile",
            false,
            CONTROL_UNAVAILABLE,
            "no execution request is observed to reconcile".to_string(),
            Some("register an execution request first".to_string()),
        )
    } else {
        control(
            "reconcile",
            true,
            CONTROL_AVAILABLE,
            "reconciliation asks the consumer lookup before any re-emission; stored receipts remain the durable truth"
                .to_string(),
            None,
        )
    };
    let retry = if let Some(request_id) = &unknown {
        control(
            "retry",
            false,
            CONTROL_BLOCKED_UNKNOWN,
            "an unknown result is never retried blindly".to_string(),
            Some(format!(
                "reconcile {request_id} through the consumer lookup before any re-emission"
            )),
        )
    } else if !input.may_request || !input.adapter_offers_delivery {
        control(
            "retry",
            false,
            CONTROL_UNAVAILABLE,
            "no delivery adapter is composed for this profile".to_string(),
            None,
        )
    } else if has_retryable {
        control(
            "retry",
            true,
            CONTROL_AVAILABLE,
            "retry replays the same request identity; the consumer deduplicates effects"
                .to_string(),
            None,
        )
    } else {
        control(
            "retry",
            false,
            CONTROL_UNAVAILABLE,
            "no observed request can be retried without blind re-emission".to_string(),
            None,
        )
    };
    vec![
        orient,
        request_execution,
        deliver,
        reconcile,
        retry,
        control(
            "pause",
            false,
            CONTROL_UNAVAILABLE,
            "the INT-01 reference adapter offers no pause operation in this base; a requested pause is never presented here as a stopped process"
                .to_string(),
            Some(
                "use the owning runtime controls outside Boards; the dossier records only observed receipts"
                    .to_string(),
            ),
        ),
        control(
            "cancel",
            false,
            CONTROL_UNAVAILABLE,
            "the INT-01 reference adapter offers no cancel operation in this base; a deadline or a rejection is not a cancellation"
                .to_string(),
            Some(
                "use the owning runtime controls outside Boards; the dossier records only observed receipts"
                    .to_string(),
            ),
        ),
        control(
            "adopt",
            false,
            CONTROL_UNAVAILABLE,
            "the reference adapter offers no adoption operation in this base; a successor reconciles receipts and claim eligibility first"
                .to_string(),
            Some("follow the handoff next check before any successor attempt".to_string()),
        ),
    ]
}
