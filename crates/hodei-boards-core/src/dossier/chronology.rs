//! Material chronology projection (HDB-150): one ordered entry
//! per owning-source fact, never a new store of state. The
//! stable order (label, kind, source, reference) is the AC1
//! characterization surface shared with the intervention tray.

use serde::{Deserialize, Serialize};

use super::{DossierExternalFinding, DossierInput, DossierObservedExecution};

/// One material chronology entry: a projection over the owning
/// sources (task revision, evidence records, request, receipts,
/// questions, decisions), never a new store of state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DossierChronologyEntry {
    /// Observation instant, Unix seconds, when the source knows one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_unix: Option<i64>,
    /// Date label as stored, when the source carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_label: Option<String>,
    /// Entry kind (`task-revision`, `evidence-record`,
    /// `execution-request`, `execution-receipt`,
    /// `task-question`, `project-decision`,
    /// `external-finding`).
    pub kind: String,
    /// Owning source service identifier.
    pub source: String,
    /// Revision the entry binds, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Referenced record identity.
    pub reference_id: String,
    /// Plain factual label (kind + reference; no narrative).
    pub summary: String,
}

/// ISO-8601 UTC label for a Unix instant (civil-from-days), used
/// only as a deterministic chronology sort key alongside stored
/// date labels.
fn iso_label(unix_seconds: i64) -> String {
    let days = unix_seconds.div_euclid(86_400);
    let seconds_of_day = unix_seconds.rem_euclid(86_400);
    let (hour, minute, second) = (
        seconds_of_day / 3_600,
        (seconds_of_day % 3_600) / 60,
        seconds_of_day % 60,
    );
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    if month <= 2 {
        year += 1;
    }
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

pub(super) fn build_chronology(
    input: &DossierInput,
    executions: &[DossierObservedExecution],
    external_findings: &[DossierExternalFinding],
) -> Vec<DossierChronologyEntry> {
    let mut entries = Vec::new();
    entries.push(DossierChronologyEntry {
        at_unix: None,
        at_label: Some(
            input
                .task
                .updated_date
                .clone()
                .unwrap_or_else(|| input.task.created_date.clone()),
        ),
        kind: "task-revision".to_string(),
        source: "native-task".to_string(),
        revision: input.task.file_revision.clone(),
        reference_id: input.task.identity.task_id.clone(),
        summary: format!("task-revision {}", input.task.identity.task_id),
    });
    let mut push_record = |record: &crate::evidence::EvidenceRecord| {
        entries.push(DossierChronologyEntry {
            at_unix: Some(record.recorded_at),
            at_label: None,
            kind: "evidence-record".to_string(),
            source: "evidence-store".to_string(),
            revision: record.task_revision.clone(),
            reference_id: record.id.clone(),
            summary: format!("evidence-record {} ({})", record.id, record.kind.as_str()),
        });
    };
    for group in input
        .evidence
        .criteria
        .iter()
        .chain(input.evidence.historical.iter())
    {
        for support in &group.supports {
            push_record(&support.record);
        }
        for record in group.claims.iter().chain(group.evaluations.iter()) {
            push_record(record);
        }
        for acceptance in &group.acceptances {
            push_record(&acceptance.record);
        }
    }
    for execution in executions {
        entries.push(DossierChronologyEntry {
            at_unix: Some(execution.issued_at_unix),
            at_label: None,
            kind: "execution-request".to_string(),
            source: "execution-outbox".to_string(),
            revision: Some(execution.task_revision.clone()),
            reference_id: execution.request_id.clone(),
            summary: format!(
                "execution-request {} ({})",
                execution.request_id, execution.phase
            ),
        });
        for receipt in &execution.receipts {
            entries.push(DossierChronologyEntry {
                at_unix: Some(receipt.issued_at_unix),
                at_label: None,
                kind: "execution-receipt".to_string(),
                source: "execution-receipts".to_string(),
                revision: Some(receipt.task_revision.clone()),
                reference_id: receipt.receipt_id.clone(),
                summary: format!(
                    "execution-receipt {} ({}/{})",
                    receipt.receipt_id, receipt.kind, receipt.verdict
                ),
            });
        }
    }
    for question in &input.questions {
        let reference_id = format!("{}#q{}", input.task.identity.task_id, question.index);
        entries.push(DossierChronologyEntry {
            at_unix: None,
            at_label: Some(question.created_date.clone()),
            kind: "task-question".to_string(),
            source: "native-task".to_string(),
            revision: input.task.file_revision.clone(),
            reference_id: reference_id.clone(),
            summary: format!(
                "task-question {reference_id} ({})",
                if question.answered {
                    "answered"
                } else {
                    "open"
                }
            ),
        });
    }
    for decision in &input.decisions {
        entries.push(DossierChronologyEntry {
            at_unix: None,
            at_label: Some(decision.date.clone()),
            kind: "project-decision".to_string(),
            source: "project-decisions".to_string(),
            revision: None,
            reference_id: decision.id.clone(),
            summary: format!("project-decision {}", decision.id),
        });
    }
    for finding in external_findings {
        entries.push(DossierChronologyEntry {
            at_unix: finding.observed_at_unix,
            at_label: None,
            kind: "external-finding".to_string(),
            source: finding.producer.clone(),
            revision: finding.anchor_hash.clone(),
            reference_id: finding.finding_id.clone(),
            summary: format!(
                "external-finding {} ({})",
                finding.finding_id, finding.status
            ),
        });
    }
    entries.sort_by(|left, right| {
        let left_label = left
            .at_unix
            .map(iso_label)
            .or_else(|| left.at_label.clone())
            .unwrap_or_default();
        let right_label = right
            .at_unix
            .map(iso_label)
            .or_else(|| right.at_label.clone())
            .unwrap_or_default();
        left_label
            .cmp(&right_label)
            .then_with(|| left.kind.cmp(&right.kind))
            .then_with(|| left.source.cmp(&right.source))
            .then_with(|| left.reference_id.cmp(&right.reference_id))
    });
    entries
}
