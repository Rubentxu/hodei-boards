//! Per-criterion evidence projection (HDB-150): candidates,
//! gaps and review decisions over each stable criterion
//! identity, plus the evidence ids a finding can resolve to.

use serde::{Deserialize, Serialize};

use crate::evidence::{EvidenceReport, RecordKind, SupportDerivedState};

use super::DossierObservedExecution;

/// Candidate behind one criterion: the latest still-current
/// execution result and/or the latest support record, kept
/// distinct because a receipt alone never accredits (AC2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierCandidate {
    /// `execution-result` or `evidence-support`.
    pub origin: String,
    /// Request identity behind an execution candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Receipt identity behind an execution candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<String>,
    /// Runtime run identity behind the candidate, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// Evidence record identity behind a support candidate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record_id: Option<String>,
    /// Derived support state, support candidates only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub derived_state: Option<String>,
    /// Task revision the candidate binds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_revision: Option<String>,
}

/// One explained gap of a criterion (AC2): why the pertinent
/// evidence does not fulfill now, with its concrete next check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierGap {
    /// Stable cause code (derived state, `missing`, ...).
    pub code: String,
    /// Record or criterion reference justifying the gap.
    pub reference_id: String,
    /// Plain explanation derived from the shared evidence state.
    pub explanation: String,
    /// Concrete next check, when determinable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check: Option<String>,
}

/// One review decision bound to a criterion identity:
/// an evaluation verdict or an acceptance presentation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierReviewDecision {
    /// Evidence record identity.
    pub record_id: String,
    /// `evaluation` or `acceptance`.
    pub kind: String,
    /// Producer string as recorded.
    pub producer: String,
    /// Evaluation verdict, evaluations only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<String>,
    /// Acceptance confirmation presentation, acceptances only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmation: Option<String>,
    /// Acceptor subject, acceptances only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptor_subject: Option<String>,
    /// Record ids this decision references.
    pub references: Vec<String>,
    /// Task revision recorded with the decision, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_revision: Option<String>,
    /// Recording instant, Unix seconds.
    pub recorded_at: i64,
}

/// Per-criterion dossier over one stable identity (AC2).
/// Historical identities keep their full group and gaps; they
/// never fulfill the current text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierCriterion {
    /// Stable criterion identity (SHA-256 of normalized text).
    pub criterion_hash: String,
    /// Criterion text observed (current or newest snapshot).
    pub criterion_text: String,
    /// Current presentation number; absent for historical groups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_index: Option<u32>,
    /// Whether this identity left the current text.
    pub historical: bool,
    /// Latest execution candidate, when one still associates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_candidate: Option<DossierCandidate>,
    /// Latest support candidate, when any support exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub support_candidate: Option<DossierCandidate>,
    /// Support record ids bound to this identity, in order.
    pub support_record_ids: Vec<String>,
    /// True only when a verified pass support applies now
    /// (the shared AG-03 derivation, never re-decided here).
    pub fulfilled_by_verified_support: bool,
    /// Why evidence is missing, stale or not verifying.
    pub gaps: Vec<DossierGap>,
    /// Evaluations and acceptances of this revision/identity.
    pub review_decisions: Vec<DossierReviewDecision>,
}

/// Evidence record ids present in one report (supports, claims,
/// evaluations and acceptances of every group). Only these ids
/// can resolve an external finding internally (AC3).
pub(super) fn evidence_record_ids(report: &EvidenceReport) -> std::collections::BTreeSet<String> {
    let mut ids = std::collections::BTreeSet::new();
    for group in report.criteria.iter().chain(report.historical.iter()) {
        for support in &group.supports {
            ids.insert(support.record.id.clone());
        }
        for record in group.claims.iter().chain(group.evaluations.iter()) {
            ids.insert(record.id.clone());
        }
        for acceptance in &group.acceptances {
            ids.insert(acceptance.record.id.clone());
        }
    }
    ids
}

fn gap_for_state(
    criterion: &crate::evidence::CriterionGroup,
    reference_id: &str,
    state: SupportDerivedState,
) -> DossierGap {
    let (code, explanation, next_check) = match state {
        SupportDerivedState::Verified => (
            "verified",
            "verified pass support applies to this criterion identity now",
            None,
        ),
        SupportDerivedState::Stale => (
            "stale",
            "the criterion identity is absent from the current text; this evidence is history for its own hash and accredits nothing current",
            Some(format!(
                "record new evidence against the current criterion text (identity {}); the historical record stays attached to its own hash",
                criterion.criterion_hash
            )),
        ),
        SupportDerivedState::StaleRevision => (
            "stale-revision",
            "the support was verified, but its recorded task or code revision differs from the current revision demanded for this view; it accredits nothing current under that demand",
            Some(format!(
                "re-run support {reference_id} against the current revisions and record new observed support for criterion identity {}",
                criterion.criterion_hash
            )),
        ),
        SupportDerivedState::NeedsRevalidation => (
            "needs-revalidation",
            "the support was verified, but a captured amend/rebase rewrite superseded the exact code revision it ran against; it accredits nothing current until revalidated, and the record stays verbatim as history",
            Some(format!(
                "re-run support {reference_id} against the rewritten code revision and record new observed support for criterion identity {}",
                criterion.criterion_hash
            )),
        ),
        SupportDerivedState::Declared => (
            "declared",
            "support is asserted but was not executed and checked here; a declaration alone never fulfills",
            Some(format!(
                "execute and record observed support for criterion identity {} before claiming fulfillment",
                criterion.criterion_hash
            )),
        ),
        SupportDerivedState::Available => (
            "available",
            "support is asserted pass with resolving artifacts, but its execution was not verified here (for example imported); it never fulfills from the import alone",
            Some(format!(
                "re-execute or re-evaluate support {} locally so its execution is verified here",
                reference_id
            )),
        ),
        SupportDerivedState::NotAvailable => (
            "not-available",
            "a referenced artifact does not resolve now; availability is never presumed from a locator",
            Some(format!(
                "restore the missing artifact of support {reference_id} or record replacement support"
            )),
        ),
        SupportDerivedState::NotRun => (
            "not-run",
            "nothing was executed for this support",
            Some(format!(
                "run the pertinent check for criterion identity {} and record its observed result",
                criterion.criterion_hash
            )),
        ),
        SupportDerivedState::Blocked => (
            "blocked",
            "execution of this support was blocked; it produced no pass",
            Some(format!(
                "unblock and re-run support {reference_id}, then record the observed result"
            )),
        ),
        SupportDerivedState::Failed => (
            "failed",
            "the support really ran and failed; it refutes rather than fulfills",
            Some(format!(
                "fix the cause of the failing support {reference_id} and record new observed support"
            )),
        ),
    };
    DossierGap {
        code: code.to_string(),
        reference_id: reference_id.to_string(),
        explanation: explanation.to_string(),
        next_check,
    }
}

pub(super) fn criterion_dossiers(
    evidence_known: bool,
    groups: &[crate::evidence::CriterionGroup],
    historical: bool,
    executions: &[DossierObservedExecution],
) -> Vec<DossierCriterion> {
    let mut out = Vec::with_capacity(groups.len());
    for group in groups {
        let execution_candidate = executions
            .iter()
            .filter(|execution| execution.criterion_hash == group.criterion_hash)
            .filter_map(|execution| {
                let receipt_id = execution.current_result_receipt_id.as_ref()?;
                let receipt = execution
                    .receipts
                    .iter()
                    .find(|receipt| &receipt.receipt_id == receipt_id)?;
                Some((execution, receipt))
            })
            .max_by(|left, right| {
                left.1
                    .issued_at_unix
                    .cmp(&right.1.issued_at_unix)
                    .then_with(|| left.0.request_id.cmp(&right.0.request_id))
            })
            .map(|(execution, receipt)| DossierCandidate {
                origin: "execution-result".to_string(),
                request_id: Some(execution.request_id.clone()),
                receipt_id: Some(receipt.receipt_id.clone()),
                run_id: receipt.run_id.clone(),
                record_id: None,
                derived_state: None,
                task_revision: Some(receipt.task_revision.clone()),
            });
        let support_candidate = group.supports.last().map(|support| DossierCandidate {
            origin: "evidence-support".to_string(),
            request_id: None,
            receipt_id: None,
            run_id: None,
            record_id: Some(support.record.id.clone()),
            derived_state: Some(support.derived_state.as_str().to_string()),
            task_revision: support.record.task_revision.clone(),
        });
        let mut gaps = Vec::new();
        if !evidence_known {
            gaps.push(DossierGap {
                code: "evidence-store-unavailable".to_string(),
                reference_id: group.criterion_hash.clone(),
                explanation:
                    "the evidence store could not be read for this dossier; missing evidence is not asserted from absence"
                        .to_string(),
                next_check: Some(
                    "restore the evidence store read and re-open the dossier".to_string(),
                ),
            });
        } else if !group.fulfilled_by_verified_support {
            if group.supports.is_empty() {
                let next_check = if historical {
                    None
                } else {
                    Some(format!(
                        "record support evidence for criterion identity {} through the existing evidence flow",
                        group.criterion_hash
                    ))
                };
                gaps.push(DossierGap {
                    code: "missing".to_string(),
                    reference_id: group.criterion_hash.clone(),
                    explanation: "no support evidence is recorded for this criterion identity"
                        .to_string(),
                    next_check,
                });
            }
            for support in &group.supports {
                if support.derived_state != SupportDerivedState::Verified {
                    gaps.push(gap_for_state(
                        group,
                        &support.record.id,
                        support.derived_state,
                    ));
                }
            }
        }
        let mut review_decisions: Vec<DossierReviewDecision> = Vec::new();
        for evaluation in &group.evaluations {
            review_decisions.push(DossierReviewDecision {
                record_id: evaluation.id.clone(),
                kind: RecordKind::Evaluation.as_str().to_string(),
                producer: evaluation.producer.clone(),
                verdict: evaluation
                    .verdict
                    .map(|verdict| verdict.as_str().to_string()),
                confirmation: None,
                acceptor_subject: None,
                references: evaluation.references.clone(),
                task_revision: evaluation.task_revision.clone(),
                recorded_at: evaluation.recorded_at,
            });
        }
        for acceptance in &group.acceptances {
            review_decisions.push(DossierReviewDecision {
                record_id: acceptance.record.id.clone(),
                kind: RecordKind::Acceptance.as_str().to_string(),
                producer: acceptance.record.producer.clone(),
                verdict: None,
                confirmation: Some(acceptance.confirmation.as_str().to_string()),
                acceptor_subject: acceptance
                    .record
                    .acceptor
                    .as_ref()
                    .map(|acceptor| acceptor.subject.clone()),
                references: acceptance.record.references.clone(),
                task_revision: acceptance.record.task_revision.clone(),
                recorded_at: acceptance.record.recorded_at,
            });
        }
        review_decisions.sort_by(|left, right| {
            left.recorded_at
                .cmp(&right.recorded_at)
                .then_with(|| left.record_id.cmp(&right.record_id))
        });
        out.push(DossierCriterion {
            criterion_hash: group.criterion_hash.clone(),
            criterion_text: group.criterion_text.clone(),
            current_index: group.current_index,
            historical,
            execution_candidate,
            support_candidate,
            support_record_ids: group
                .supports
                .iter()
                .map(|support| support.record.id.clone())
                .collect(),
            fulfilled_by_verified_support: group.fulfilled_by_verified_support,
            gaps,
            review_decisions,
        });
    }
    out
}
