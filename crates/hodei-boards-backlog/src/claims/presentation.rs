//! JSON and plain-text forms of claim records and eligibility
//! reports (extracted verbatim from `claims.rs`, HDB-180).

use hodei_boards_core::ClaimRecord;
use serde_json::{json, Value};

use super::eligibility::EligibilityReport;

/// JSON form of one claim record (shared by CLI/MCP/API surfaces).
/// The record alone cannot know whether its provider is shared, so
/// the caller declares the effective provider's scope visibility
/// (`local`, `shared-clone`, `shared-service` or `unknown`); a
/// local reservation is never presented as shared authority.
#[must_use]
pub fn claim_record_json(record: &ClaimRecord, claim_scope_visibility: &str) -> Value {
    json!({
        "scope": record.scope,
        "provider": record.provider,
        "claimScopeVisibility": claim_scope_visibility,
        "status": record.status,
        "holderSubject": record.holder_subject,
        "holderKind": record.holder_kind,
        "holderAccount": record.holder_account,
        "generation": record.generation,
        "leaseExpiresAtUnix": record.lease_expires_at_unix,
        "observedRevision": record.observed_revision,
        "quarantined": record.quarantined,
        "unresolvedOperations": record.unresolved_operations,
        "expiryProvesStop": false,
        "delegationSupported": hodei_boards_core::provider_supports_verified_delegation(&record.provider),
    })
}

/// JSON form of an eligibility report (shared by CLI/MCP/API).
#[must_use]
pub fn eligibility_json(report: &EligibilityReport) -> Value {
    json!({
        "taskId": report.task_id,
        "status": report.status,
        "isReady": report.is_ready,
        "isBlocked": report.is_blocked,
        "visibleBlockingDependencies": report.visible_blocking_dependencies,
        "hiddenOrMissingDependencies": report.hidden_or_missing_dependencies,
        "authorization": report.authorization,
        "claimState": report.claim_state,
        "claimHolderSubject": report.claim_holder_subject,
        "claimGeneration": report.claim_generation,
        "leaseExpiresAtUnix": report.lease_expires_at_unix,
        "expiryProvesStop": false,
        "provider": report.provider,
        "claimScopeVisibility": report.claim_scope_visibility,
        "delegationSupported": report.delegation_supported,
        "freshness": report.freshness,
        "eligible": report.eligible,
        "reasons": report.reasons,
        "resumeCondition": report.resume_condition,
        "dependents": report.dependents,
        "dependentsCount": report.dependents_count,
        "suggestionDoesNotReserve": report.suggestion_does_not_reserve,
    })
}

/// Plain-text form of an eligibility report.
#[must_use]
pub fn render_eligibility_plain(report: &EligibilityReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("Task {} ({})\n", report.task_id, report.status));
    out.push_str(&format!(
        "Ready: {} (baseline readiness; not the same as free)\n",
        report.is_ready
    ));
    out.push_str(&format!("Eligible: {}\n", report.eligible));
    out.push_str(&format!("Authorization: {}\n", report.authorization));
    out.push_str(&format!(
        "Claim: {} (provider {}, generation {})\n",
        report.claim_state,
        report.provider,
        report
            .claim_generation
            .map(|generation| generation.to_string())
            .unwrap_or_else(|| "-".to_string())
    ));
    out.push_str(&format!(
        "Claim scope visibility: {}\n",
        report.claim_scope_visibility
    ));
    if let Some(holder) = &report.claim_holder_subject {
        out.push_str(&format!("Holder: {holder}\n"));
    }
    if let Some(expires) = report.lease_expires_at_unix {
        let note = if report.claim_state == "expired" {
            " (expiry does not prove holder stopped)"
        } else {
            ""
        };
        out.push_str(&format!("Lease expires at: {expires}{note}\n"));
    }
    out.push_str(&format!("Freshness: {}\n", report.freshness));
    out.push_str(&format!(
        "Visible blocking dependencies: {}\n",
        if report.visible_blocking_dependencies.is_empty() {
            "-".to_string()
        } else {
            report.visible_blocking_dependencies.join(", ")
        }
    ));
    out.push_str(&format!(
        "Hidden or missing dependencies: {}\n",
        report.hidden_or_missing_dependencies
    ));
    out.push_str(&format!(
        "Dependents impact: {} ({})\n",
        report.dependents_count,
        if report.dependents.is_empty() {
            "-".to_string()
        } else {
            report.dependents.join(", ")
        }
    ));
    out.push_str(&format!(
        "Delegation supported: {}\n",
        report.delegation_supported
    ));
    out.push_str(&format!("Reasons: {}\n", report.reasons.join(", ")));
    out.push_str(&format!("Resume: {}\n", report.resume_condition));
    out
}
