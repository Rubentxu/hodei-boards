//! Change proposals with recoverable conflicts (HDB-34 / AG-04).
//!
//! A change proposal is a deterministic preview of one or more task
//! edits, reviewed before any effect. The preview token is opaque and
//! bound to the tenant, actor and scope that produced it plus the exact
//! fingerprint of targets, expected revisions and observed claims:
//! moving the token to another tenant, actor or scope fails closed, and
//! revalidation against the current revision and claim happens before
//! every effect.
//!
//! Effects of a batch are reported per item as explicit receipts:
//! `confirmed`, `rejected`, `failed` or `indeterminate`. There is no
//! distributed transaction: a confirmed item keeps its receipt and is
//! never replayed when a batch is retried; an operation whose response
//! was lost is reconciled by its operation identity against the
//! observed current state before repeating any effect. The UI only
//! announces confirmation when a pertinent receipt exists.
//!
//! Limits: this contract does not implement character-level concurrent
//! editing (no CRDT), a diff never grants permissions, and there is no
//! global rollback of commits across repositories.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::claims::ClaimRecord;
use crate::evidence::{is_sha256_hex, sha256_hex};

/// Capability identifier of the Hodei change-proposal surfaces.
pub const CHANGE_CAPABILITY: &str = "hodei-boards/change-proposal@1";
/// Baseline batch contract that the Backlog profile keeps unchanged.
pub const BASELINE_BATCH_CONTRACT: &str = "backlog.md/batch@baseline";
/// Prefix of preview tokens.
pub const PREVIEW_TOKEN_PREFIX: &str = "hdbprev1";
/// Conflict code used when a task moved between preview and apply.
pub const CODE_TASK_CHANGED: &str = "TASK_CHANGED";
/// Failure code when the claim reservoir changed since preview.
pub const CODE_CLAIM_CHANGED: &str = "CLAIM_CHANGED";
/// Failure code when a preview token is presented by another binder.
pub const CODE_TOKEN_NOT_TRANSFERABLE: &str = "PREVIEW_TOKEN_NOT_TRANSFERABLE";
/// Failure code for a malformed or unknown token.
pub const CODE_TOKEN_INVALID: &str = "PREVIEW_TOKEN_INVALID";
/// Failure code when a confirmed receipt lacks valid receipt identity or revision.
pub const CODE_RECEIPT_MISSING_EVIDENCE: &str = "RECEIPT_MISSING_EVIDENCE";

/// Typed failures of the change-proposal contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProposalError {
    /// A field does not satisfy its contract.
    InvalidField(&'static str),
    /// The token is malformed or does not match its recorded fingerprint.
    InvalidToken,
    /// The token belongs to another tenant, actor or scope.
    TokenNotTransferable,
    /// The observed claim no longer matches the preview snapshot.
    ClaimChanged,
    /// A confirmed receipt must carry its receipt identity and result.
    ReceiptMissingEvidence,
}

impl ProposalError {
    /// Stable failure code for surfaces.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::InvalidToken => CODE_TOKEN_INVALID,
            Self::TokenNotTransferable => CODE_TOKEN_NOT_TRANSFERABLE,
            Self::ClaimChanged => CODE_CLAIM_CHANGED,
            Self::InvalidField(_) | Self::ReceiptMissingEvidence => "INVALID_INPUT",
        }
    }
}

impl fmt::Display for ProposalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidField(field) => write!(f, "invalid change proposal field: {field}"),
            Self::InvalidToken => f.write_str("preview token is invalid"),
            Self::TokenNotTransferable => {
                f.write_str("preview token does not belong to this tenant, actor and scope")
            }
            Self::ClaimChanged => f.write_str("claim state changed since preview"),
            Self::ReceiptMissingEvidence => {
                f.write_str("confirmed item requires a pertinent receipt")
            }
        }
    }
}

impl std::error::Error for ProposalError {}

/// Explicit binder of a preview: tenant, actor and coordination scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposalBinding {
    /// Tenant or account that owns the preview.
    pub tenant: String,
    /// Explicit actor identity (never derived from task fields).
    pub actor: String,
    /// Coordination scope (profile, source or project descriptor).
    pub scope: String,
}

impl ProposalBinding {
    /// Validates that every binding part is present and clean.
    pub fn validate(&self) -> Result<(), ProposalError> {
        for (label, value) in [
            ("tenant", &self.tenant),
            ("actor", &self.actor),
            ("scope", &self.scope),
        ] {
            let trimmed = value.trim();
            if trimmed.is_empty()
                || trimmed.len() > 2048
                || trimmed.chars().any(char::is_control)
                || trimmed != value
            {
                return Err(ProposalError::InvalidField(label));
            }
        }
        Ok(())
    }
}

/// Claim state observed for one scope at preview time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimSnapshot {
    /// Effective claim provider observed.
    pub provider: String,
    /// Claim record status observed (`active`, `released` or `none`).
    pub status: String,
    /// Whether the lease was active at observation time.
    pub was_active: bool,
    /// Holder subject observed, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_subject: Option<String>,
    /// Fencing generation observed, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// Quarantine flag observed.
    #[serde(default)]
    pub quarantined: bool,
    /// Unresolved operation count observed.
    #[serde(default)]
    pub unresolved_operations: u64,
}

impl ClaimSnapshot {
    /// Captures the claim state of one scope at `now_unix`.
    #[must_use]
    pub fn from_record(record: Option<&ClaimRecord>, now_unix: i64) -> Self {
        match record {
            Some(record) => Self {
                provider: record.provider.clone(),
                status: record.status.clone(),
                was_active: record.is_active_at(now_unix),
                holder_subject: record.holder_subject.clone(),
                generation: Some(record.generation),
                quarantined: record.quarantined,
                unresolved_operations: record.unresolved_operations,
            },
            None => Self {
                provider: String::new(),
                status: "none".to_string(),
                was_active: false,
                holder_subject: None,
                generation: None,
                quarantined: false,
                unresolved_operations: 0,
            },
        }
    }

    /// Failure code when the current claim no longer matches this snapshot.
    pub fn still_valid(
        &self,
        current: Option<&ClaimRecord>,
        now_unix: i64,
    ) -> Result<ClaimSnapshot, ProposalError> {
        let observed = Self::from_record(current, now_unix);
        if observed.quarantined || observed.unresolved_operations > 0 {
            return Err(ProposalError::ClaimChanged);
        }
        if self.was_active {
            if !observed.was_active
                || observed.holder_subject != self.holder_subject
                || observed.generation != self.generation
                || observed.provider != self.provider
            {
                return Err(ProposalError::ClaimChanged);
            }
            return Ok(observed);
        }
        if observed.was_active
            || observed.provider != self.provider
            || observed.status != self.status
            || observed.generation != self.generation
        {
            return Err(ProposalError::ClaimChanged);
        }
        Ok(observed)
    }
}

/// Deterministic target fingerprint carried by a preview token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewTargetBinding {
    /// Visible task identifier targeted by the change.
    pub task_id: String,
    /// Revision (SHA-256 of raw bytes) expected before applying.
    pub expected_revision: String,
    /// SHA-256 of the exact proposed document.
    pub proposed_sha256: String,
    /// Claim snapshot observed at preview.
    pub claim: ClaimSnapshot,
}

fn push_field(buffer: &mut String, value: &str) {
    buffer.push_str(&value.len().to_string());
    buffer.push(':');
    buffer.push_str(value);
    buffer.push('|');
}

fn canonical_targets(targets: &[PreviewTargetBinding]) -> String {
    let mut sorted: Vec<&PreviewTargetBinding> = targets.iter().collect();
    sorted.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    let mut buffer = String::new();
    for target in sorted {
        push_field(&mut buffer, &target.task_id);
        push_field(&mut buffer, &target.expected_revision);
        push_field(&mut buffer, &target.proposed_sha256);
        push_field(&mut buffer, &target.claim.provider);
        push_field(&mut buffer, &target.claim.status);
        push_field(
            &mut buffer,
            if target.claim.was_active {
                "active"
            } else {
                "inactive"
            },
        );
        push_field(
            &mut buffer,
            target.claim.holder_subject.as_deref().unwrap_or(""),
        );
        push_field(
            &mut buffer,
            &target.claim.generation.unwrap_or(0).to_string(),
        );
        push_field(
            &mut buffer,
            if target.claim.quarantined {
                "quarantined"
            } else {
                "clear"
            },
        );
        push_field(&mut buffer, &target.claim.unresolved_operations.to_string());
    }
    buffer
}

/// Computes the fingerprint of a binding, its targets and a nonce.
#[must_use]
pub fn preview_fingerprint(
    binding: &ProposalBinding,
    targets: &[PreviewTargetBinding],
    nonce: &str,
) -> String {
    let mut buffer = String::new();
    push_field(&mut buffer, PREVIEW_TOKEN_PREFIX);
    push_field(&mut buffer, &binding.tenant);
    push_field(&mut buffer, &binding.actor);
    push_field(&mut buffer, &binding.scope);
    push_field(&mut buffer, nonce);
    push_field(&mut buffer, &canonical_targets(targets));
    sha256_hex(buffer.as_bytes())
}

/// Mints an opaque preview token bound to `binding`, `targets` and `nonce`.
pub fn mint_preview_token(
    binding: &ProposalBinding,
    targets: &[PreviewTargetBinding],
    nonce: &str,
) -> Result<String, ProposalError> {
    binding.validate()?;
    if nonce.is_empty() || nonce.chars().any(char::is_control) {
        return Err(ProposalError::InvalidField("nonce"));
    }
    for target in targets {
        if target.task_id.trim().is_empty()
            || !is_sha256_hex(&target.expected_revision)
            || !is_sha256_hex(&target.proposed_sha256)
        {
            return Err(ProposalError::InvalidField("targets"));
        }
    }
    let fingerprint = preview_fingerprint(binding, targets, nonce);
    Ok(format!("{PREVIEW_TOKEN_PREFIX}-{fingerprint}"))
}

/// Revalidates a preview token against the presented binding and the
/// recorded targets. Any mismatch fails closed; a different tenant,
/// actor or scope is reported as not transferable.
pub fn validate_preview_token(
    token: &str,
    recorded_binding: &ProposalBinding,
    presented_binding: &ProposalBinding,
    targets: &[PreviewTargetBinding],
    nonce: &str,
) -> Result<(), ProposalError> {
    validate_preview_token_for_review(
        token,
        recorded_binding,
        presented_binding,
        targets,
        nonce,
        false,
    )
}

/// Revalidates a preview token for a review read or transfer
/// (HDB-328). The fingerprint is always recomputed over the
/// *recorded* binding, targets and nonce, so token integrity never
/// depends on the presenter. Tenant and scope must always match.
/// When `allow_actor_change` is set (the local-profile bandeja
/// review surface, where actors are self-declared), a different
/// presented actor is accepted and the take re-binds the stored
/// preview to that actor preserving the original proposer
/// (`previousProposerActor` in the sidecar, HDB-328 corrector);
/// otherwise any binding difference is not transferable, exactly
/// as in [`validate_preview_token`]. Hosted callers pass `false`
/// and keep the verified-principal binding of HDB-34.
pub fn validate_preview_token_for_review(
    token: &str,
    recorded_binding: &ProposalBinding,
    presented_binding: &ProposalBinding,
    targets: &[PreviewTargetBinding],
    nonce: &str,
    allow_actor_change: bool,
) -> Result<(), ProposalError> {
    let Some(fingerprint) = token.strip_prefix(&format!("{PREVIEW_TOKEN_PREFIX}-")) else {
        return Err(ProposalError::InvalidToken);
    };
    if !is_sha256_hex(fingerprint) {
        return Err(ProposalError::InvalidToken);
    }
    let binding_ok = if allow_actor_change {
        recorded_binding.tenant == presented_binding.tenant
            && recorded_binding.scope == presented_binding.scope
    } else {
        recorded_binding == presented_binding
    };
    if !binding_ok {
        return Err(ProposalError::TokenNotTransferable);
    }
    let expected = preview_fingerprint(recorded_binding, targets, nonce);
    if expected != fingerprint {
        return Err(ProposalError::InvalidToken);
    }
    Ok(())
}

/// Per-item effect state reported by a batch receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EffectState {
    /// Effect observed and confirmed with a receipt.
    Confirmed,
    /// Effect refused before writing (for example a conflict).
    Rejected,
    /// Effect failed without a confirmed result.
    Failed,
    /// Effect outcome cannot be determined; reconcile before repeating.
    Indeterminate,
}

/// Receipt of one item's effect. Confirmation requires identity and
/// resulting revision: a state alone never announces success.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemReceipt {
    /// Stable operation identity of this item effect.
    pub operation_id: String,
    /// Visible task identifier.
    pub task_id: String,
    /// Reported effect state.
    pub state: EffectState,
    /// Machine failure/conflict code when not confirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// Human message when not confirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Revision expected before the effect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<String>,
    /// Revision observed after the effect (required for confirmation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resulting_revision: Option<String>,
    /// Opaque receipt identity (required for confirmation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<String>,
    /// True when the receipt was derived by reconciliation instead of a
    /// live write response.
    #[serde(default)]
    pub reconciled: bool,
}

impl ItemReceipt {
    /// Builds a confirmed receipt with a deterministic receipt id.
    #[must_use]
    pub fn confirmed(
        operation_id: &str,
        task_id: &str,
        expected_revision: Option<String>,
        resulting_revision: &str,
        reconciled: bool,
    ) -> Self {
        Self {
            operation_id: operation_id.to_string(),
            task_id: task_id.to_string(),
            state: EffectState::Confirmed,
            code: None,
            message: None,
            expected_revision,
            resulting_revision: Some(resulting_revision.to_string()),
            receipt_id: Some(receipt_id(operation_id, task_id, resulting_revision)),
            reconciled,
        }
    }

    /// Builds a non-confirmed receipt that never carries a receipt id.
    #[must_use]
    pub fn not_confirmed(
        operation_id: &str,
        task_id: &str,
        state: EffectState,
        code: &str,
        message: impl Into<String>,
        expected_revision: Option<String>,
        reconciled: bool,
    ) -> Self {
        Self {
            operation_id: operation_id.to_string(),
            task_id: task_id.to_string(),
            state,
            code: Some(code.to_string()),
            message: Some(message.into()),
            expected_revision,
            resulting_revision: None,
            receipt_id: None,
            reconciled,
        }
    }

    /// Whether this receipt is a valid confirmation: state plus
    /// pertinent receipt identity and resulting revision.
    #[must_use]
    pub fn is_confirmed_with_receipt(&self) -> bool {
        self.state == EffectState::Confirmed
            && self
                .receipt_id
                .as_deref()
                .is_some_and(|id| id.starts_with("rcpt-") && id.len() > 5)
            && self
                .resulting_revision
                .as_deref()
                .is_some_and(is_sha256_hex)
    }

    /// Projects this receipt into its fail-closed effective form.
    ///
    /// A `confirmed` item without a pertinent receipt identity and a valid
    /// resulting SHA-256 revision is downgraded to `indeterminate` so UI and
    /// agent readers never observe a false confirmation.
    #[must_use]
    pub fn into_projected(self) -> Self {
        if self.state == EffectState::Confirmed && !self.is_confirmed_with_receipt() {
            return Self::not_confirmed(
                &self.operation_id,
                &self.task_id,
                EffectState::Indeterminate,
                CODE_RECEIPT_MISSING_EVIDENCE,
                "confirmed state lacks a pertinent receipt identity or resulting revision",
                self.expected_revision,
                self.reconciled,
            );
        }
        self
    }

    /// Validates receipt invariants; fail-closed on false confirmation.
    pub fn validate(&self) -> Result<(), ProposalError> {
        if self.operation_id.trim().is_empty() || self.task_id.trim().is_empty() {
            return Err(ProposalError::InvalidField("receipt"));
        }
        if self.state == EffectState::Confirmed {
            if !self.is_confirmed_with_receipt() {
                return Err(ProposalError::ReceiptMissingEvidence);
            }
        } else if self.receipt_id.is_some() || self.resulting_revision.is_some() {
            return Err(ProposalError::ReceiptMissingEvidence);
        }
        Ok(())
    }
}

/// Deterministic receipt identity for a confirmed effect.
#[must_use]
pub fn receipt_id(operation_id: &str, task_id: &str, resulting_revision: &str) -> String {
    let seed = format!("{operation_id}|{task_id}|{resulting_revision}");
    format!("rcpt-{}", &sha256_hex(seed.as_bytes())[..32])
}

/// Per-item batch receipt. A batch never promises a distributed
/// transaction; every item carries its own outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchReceipt {
    /// Capability that produced this receipt.
    pub capability: String,
    /// Batch operation identity.
    pub batch_id: String,
    /// Receipts in target order.
    pub items: Vec<ItemReceipt>,
    /// Count of confirmed items.
    pub confirmed: usize,
    /// Count of rejected items.
    pub rejected: usize,
    /// Count of failed items.
    pub failed: usize,
    /// Count of indeterminate items.
    pub indeterminate: usize,
}

impl BatchReceipt {
    /// Builds a batch receipt with consistent per-state counters.
    #[must_use]
    pub fn from_items(batch_id: &str, items: Vec<ItemReceipt>) -> Self {
        let mut receipt = Self {
            capability: CHANGE_CAPABILITY.to_string(),
            batch_id: batch_id.to_string(),
            items,
            confirmed: 0,
            rejected: 0,
            failed: 0,
            indeterminate: 0,
        };
        receipt.recount();
        receipt
    }

    /// Projects each item fail-closed and recomputes counters in one pass.
    ///
    /// A `confirmed` item lacking a pertinent receipt identity and a valid
    /// resulting SHA-256 revision is downgraded to `indeterminate`, so item
    /// states and batch counters always come from the same projection.
    pub fn recount(&mut self) {
        self.confirmed = 0;
        self.rejected = 0;
        self.failed = 0;
        self.indeterminate = 0;
        for item in &mut self.items {
            if item.state == EffectState::Confirmed && !item.is_confirmed_with_receipt() {
                *item = ItemReceipt::not_confirmed(
                    &item.operation_id,
                    &item.task_id,
                    EffectState::Indeterminate,
                    CODE_RECEIPT_MISSING_EVIDENCE,
                    "confirmed state lacks a pertinent receipt identity or resulting revision",
                    item.expected_revision.clone(),
                    item.reconciled,
                );
            }
            match item.state {
                EffectState::Confirmed => self.confirmed += 1,
                EffectState::Rejected => self.rejected += 1,
                EffectState::Failed => self.failed += 1,
                EffectState::Indeterminate => self.indeterminate += 1,
            }
        }
    }

    /// Receipt of one task, if present.
    #[must_use]
    pub fn item_for(&self, task_id: &str) -> Option<&ItemReceipt> {
        self.items.iter().find(|item| item.task_id == task_id)
    }

    /// Whether every item is confirmed with a pertinent receipt.
    #[must_use]
    pub fn all_confirmed(&self) -> bool {
        !self.items.is_empty()
            && self
                .items
                .iter()
                .all(ItemReceipt::is_confirmed_with_receipt)
    }
}

/// Observed relation between a target's current revision and its
/// previewed revisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObservedEffect {
    /// Current revision equals the proposed revision: effect applied.
    Applied,
    /// Current revision equals the expected revision: not applied yet.
    NotApplied,
    /// Current revision is neither: another writer intervened.
    Diverged,
}

/// Classifies observed state against expected and proposed revisions.
#[must_use]
pub fn observe_effect(
    current_revision: &str,
    expected_revision: &str,
    proposed_revision: &str,
) -> ObservedEffect {
    if current_revision == proposed_revision {
        ObservedEffect::Applied
    } else if current_revision == expected_revision {
        ObservedEffect::NotApplied
    } else {
        ObservedEffect::Diverged
    }
}

/// Pure reconciliation decision for one item before repeating effects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reconciliation {
    /// A valid confirmation already existed; do not repeat the effect.
    AlreadyConfirmed(ItemReceipt),
    /// The effect is observed applied (response was lost); confirm now.
    ObserveConfirmed(ItemReceipt),
    /// Not applied yet and expected revision still holds; apply now.
    ApplyNow,
    /// Another writer changed the task; conflict and preserve candidate.
    Conflict(ItemReceipt),
    /// A previously attempted operation diverged; indeterminate state.
    Indeterminate(ItemReceipt),
}

/// Reconciles one item by operation identity and observed revision
/// before repeating any effect.
#[must_use]
pub fn reconcile_pending(
    operation_id: &str,
    task_id: &str,
    expected_revision: &str,
    proposed_revision: &str,
    current_revision: &str,
    prior: Option<&ItemReceipt>,
    was_prepared: bool,
) -> Reconciliation {
    if let Some(prior) = prior {
        if prior.state == EffectState::Confirmed && prior.is_confirmed_with_receipt() {
            return Reconciliation::AlreadyConfirmed(prior.clone());
        }
    }
    match observe_effect(current_revision, expected_revision, proposed_revision) {
        ObservedEffect::Applied => Reconciliation::ObserveConfirmed(ItemReceipt::confirmed(
            operation_id,
            task_id,
            Some(expected_revision.to_string()),
            current_revision,
            true,
        )),
        ObservedEffect::NotApplied => {
            if was_prepared {
                // An earlier attempt was recorded but never wrote; the
                // task still holds the expected revision, so it is safe
                // to perform the effect now.
                Reconciliation::ApplyNow
            } else {
                Reconciliation::ApplyNow
            }
        }
        ObservedEffect::Diverged => {
            if was_prepared {
                Reconciliation::Indeterminate(ItemReceipt::not_confirmed(
                    operation_id,
                    task_id,
                    EffectState::Indeterminate,
                    "OPERATION_INDETERMINATE",
                    "a previous attempt exists and the task moved to an unexpected revision",
                    Some(expected_revision.to_string()),
                    true,
                ))
            } else {
                Reconciliation::Conflict(ItemReceipt::not_confirmed(
                    operation_id,
                    task_id,
                    EffectState::Rejected,
                    CODE_TASK_CHANGED,
                    "task changed between preview and apply",
                    Some(expected_revision.to_string()),
                    false,
                ))
            }
        }
    }
}

/// Conflict view shown to the person when a target moved between
/// preview and apply: original, proposed and current state, with the
/// preserved candidate and the option to redo the proposal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictView {
    /// Machine conflict code (always `TASK_CHANGED`).
    pub code: String,
    /// Targeted task identifier.
    pub task_id: String,
    /// Original content observed at preview.
    pub original: String,
    /// Proposal the person reviewed.
    pub proposed: String,
    /// Current content observed on reread.
    pub current: String,
    /// Revision expected by the preview.
    pub expected_revision: String,
    /// Revision observed on reread.
    pub current_revision: String,
    /// True when the local candidate was preserved.
    pub preserved_candidate: bool,
    /// True when a new proposal can be built from the current state.
    pub can_redo: bool,
}

/// Deterministic operation identity for one item effect.
#[must_use]
pub fn item_operation_id(batch_id: &str, task_id: &str, expected_revision: &str) -> String {
    let seed = format!("{batch_id}|{task_id}|{expected_revision}");
    format!("op-{}", &sha256_hex(seed.as_bytes())[..32])
}

/// Whether a batch retry may reuse an existing confirmed receipt
/// instead of repeating the effect (always true by identity).
#[must_use]
pub fn reuse_confirmed(prior: Option<&ItemReceipt>) -> bool {
    prior.is_some_and(|receipt| {
        receipt.state == EffectState::Confirmed && receipt.is_confirmed_with_receipt()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(actor: &str) -> ProposalBinding {
        ProposalBinding {
            tenant: "acme".to_string(),
            actor: actor.to_string(),
            scope: "backlog:main".to_string(),
        }
    }

    fn claim(active: bool) -> ClaimSnapshot {
        ClaimSnapshot {
            provider: if active {
                "compatible-file".to_string()
            } else {
                String::new()
            },
            status: if active { "active" } else { "none" }.to_string(),
            was_active: active,
            holder_subject: active.then(|| "alice".to_string()),
            generation: active.then_some(1),
            quarantined: false,
            unresolved_operations: 0,
        }
    }

    fn target(claim: ClaimSnapshot) -> PreviewTargetBinding {
        PreviewTargetBinding {
            task_id: "TASK-1".to_string(),
            expected_revision: "1".repeat(64),
            proposed_sha256: "2".repeat(64),
            claim,
        }
    }

    #[test]
    fn token_is_bound_to_tenant_actor_and_scope() {
        let recorded = binding("alice");
        let targets = vec![target(claim(false))];
        let token = mint_preview_token(&recorded, &targets, "nonce-1").expect("token");
        validate_preview_token(&token, &recorded, &recorded, &targets, "nonce-1")
            .expect("same binding");
        for other in [
            ProposalBinding {
                actor: "bob".to_string(),
                ..recorded.clone()
            },
            ProposalBinding {
                tenant: "other".to_string(),
                ..recorded.clone()
            },
            ProposalBinding {
                scope: "backlog:other".to_string(),
                ..recorded.clone()
            },
        ] {
            assert_eq!(
                validate_preview_token(&token, &recorded, &other, &targets, "nonce-1"),
                Err(ProposalError::TokenNotTransferable)
            );
        }
        // Fingerprint cannot be moved to different targets or nonce.
        let other_targets = vec![PreviewTargetBinding {
            expected_revision: "3".repeat(64),
            ..target(claim(false))
        }];
        assert_eq!(
            validate_preview_token(&token, &recorded, &recorded, &other_targets, "nonce-1"),
            Err(ProposalError::InvalidToken)
        );
        assert_eq!(
            validate_preview_token(&token, &recorded, &recorded, &targets, "nonce-2"),
            Err(ProposalError::InvalidToken)
        );
        assert_eq!(
            validate_preview_token("bogus", &recorded, &recorded, &targets, "nonce-1"),
            Err(ProposalError::InvalidToken)
        );
    }

    #[test]
    fn changed_claim_invalidates_the_preview_snapshot() {
        let active = claim(true);
        // Active holder keeps its generation and lease: still valid.
        let record = ClaimRecord {
            scope: "TASK-1".to_string(),
            provider: "compatible-file".to_string(),
            status: "active".to_string(),
            holder_subject: Some("alice".to_string()),
            holder_kind: Some("local".to_string()),
            holder_account: None,
            generation: 1,
            lease_expires_at_unix: 200,
            observed_revision: None,
            quarantined: false,
            unresolved_operations: 0,
            session_id: None,
        };
        active
            .still_valid(Some(&record), 150)
            .expect("same active claim");
        // Lease expired: claim is no longer valid.
        assert_eq!(
            active.still_valid(Some(&record), 250),
            Err(ProposalError::ClaimChanged)
        );
        // Different generation (fenced) is rejected.
        let mut fenced = record.clone();
        fenced.generation = 2;
        assert_eq!(
            active.still_valid(Some(&fenced), 150),
            Err(ProposalError::ClaimChanged)
        );
        // Quarantine always fails closed.
        let mut quarantined = record.clone();
        quarantined.quarantined = true;
        assert_eq!(
            active.still_valid(Some(&quarantined), 150),
            Err(ProposalError::ClaimChanged)
        );
        // Preview without a claim rejects a claim that appeared later.
        let unclaimed = claim(false);
        unclaimed.still_valid(None, 150).expect("still unclaimed");
        assert_eq!(
            unclaimed.still_valid(Some(&record), 150),
            Err(ProposalError::ClaimChanged)
        );
    }

    #[test]
    fn confirmation_requires_pertinent_receipt() {
        let confirmed = ItemReceipt::confirmed(
            "op-1",
            "TASK-1",
            Some("a".repeat(64)),
            &"b".repeat(64),
            false,
        );
        confirmed.validate().expect("valid confirmation");
        assert!(confirmed.is_confirmed_with_receipt());
        assert!(confirmed
            .receipt_id
            .as_deref()
            .expect("id")
            .starts_with("rcpt-"));

        let mut missing = confirmed.clone();
        missing.receipt_id = None;
        assert_eq!(
            missing.validate(),
            Err(ProposalError::ReceiptMissingEvidence)
        );
        assert!(!missing.is_confirmed_with_receipt());

        let rejected = ItemReceipt::not_confirmed(
            "op-1",
            "TASK-1",
            EffectState::Rejected,
            CODE_TASK_CHANGED,
            "changed",
            Some("a".repeat(64)),
            false,
        );
        rejected.validate().expect("valid rejection");
        assert!(rejected.receipt_id.is_none());
        assert!(!rejected.is_confirmed_with_receipt());

        let mut forged = rejected.clone();
        forged.receipt_id = Some("rcpt-forged".to_string());
        assert_eq!(
            forged.validate(),
            Err(ProposalError::ReceiptMissingEvidence)
        );
    }

    #[test]
    fn batch_receipt_reports_every_state_and_never_overclaims() {
        let items = vec![
            ItemReceipt::confirmed("op-1", "TASK-1", None, &"c".repeat(64), false),
            ItemReceipt::not_confirmed(
                "op-2",
                "TASK-2",
                EffectState::Rejected,
                CODE_TASK_CHANGED,
                "changed",
                None,
                false,
            ),
            ItemReceipt::not_confirmed(
                "op-3",
                "TASK-3",
                EffectState::Failed,
                "VALIDATION",
                "invalid",
                None,
                false,
            ),
            ItemReceipt::not_confirmed(
                "op-4",
                "TASK-4",
                EffectState::Indeterminate,
                "OPERATION_INDETERMINATE",
                "unknown",
                None,
                true,
            ),
        ];
        let receipt = BatchReceipt::from_items("batch-1", items);
        assert_eq!(receipt.confirmed, 1);
        assert_eq!(receipt.rejected, 1);
        assert_eq!(receipt.failed, 1);
        assert_eq!(receipt.indeterminate, 1);
        assert!(!receipt.all_confirmed());
        assert_eq!(receipt.capability, CHANGE_CAPABILITY);
        assert!(receipt
            .item_for("TASK-1")
            .expect("item")
            .is_confirmed_with_receipt());
        // A batch whose confirmed state lacks a receipt downgrades it to
        // indeterminate and derives counters from the same projection.
        let mut broken = receipt.clone();
        broken.items[0].receipt_id = None;
        broken.recount();
        assert_eq!(broken.confirmed, 0);
        assert_eq!(broken.rejected, 1);
        assert_eq!(broken.failed, 1);
        assert_eq!(broken.indeterminate, 2);
        assert_eq!(broken.items[0].state, EffectState::Indeterminate);
        assert_eq!(
            broken.items[0].code.as_deref(),
            Some(CODE_RECEIPT_MISSING_EVIDENCE)
        );
        assert!(broken.items[0].receipt_id.is_none());
        assert!(broken.items[0].resulting_revision.is_none());
        assert_eq!(
            broken.confirmed + broken.rejected + broken.failed + broken.indeterminate,
            broken.items.len()
        );
    }

    #[test]
    fn mixed_batch_downgrades_unrevised_item_and_preserves_valid_confirmation() {
        let valid_rev = "a".repeat(64);
        let valid = ItemReceipt::confirmed("op-valid", "TASK-1", None, &valid_rev, false);
        let mut missing_revision =
            ItemReceipt::confirmed("op-no-rev", "TASK-2", None, &"b".repeat(64), false);
        missing_revision.resulting_revision = None;

        let batch = BatchReceipt::from_items("batch-mixed", vec![valid.clone(), missing_revision]);
        assert_eq!(batch.confirmed, 1);
        assert_eq!(batch.rejected, 0);
        assert_eq!(batch.failed, 0);
        assert_eq!(batch.indeterminate, 1);
        assert!(!batch.all_confirmed());
        assert_eq!(
            batch.confirmed + batch.rejected + batch.failed + batch.indeterminate,
            batch.items.len()
        );
        assert_eq!(batch.items[0], valid);
        assert_eq!(batch.items[1].state, EffectState::Indeterminate);
        assert_eq!(
            batch.items[1].code.as_deref(),
            Some(CODE_RECEIPT_MISSING_EVIDENCE)
        );
        assert!(batch.items[1].receipt_id.is_none());
        assert!(batch.items[1].resulting_revision.is_none());
    }

    #[test]
    fn empty_batch_does_not_credit_success() {
        let empty = BatchReceipt::from_items("batch-empty", Vec::new());
        assert_eq!(empty.confirmed, 0);
        assert_eq!(empty.rejected, 0);
        assert_eq!(empty.failed, 0);
        assert_eq!(empty.indeterminate, 0);
        assert!(empty.items.is_empty());
        assert!(!empty.all_confirmed());
    }

    #[test]
    fn reconciliation_by_identity_avoids_duplicate_effects() {
        let expected = "1".repeat(64);
        let proposed = "2".repeat(64);
        let op = item_operation_id("batch-1", "TASK-1", &expected);
        // Lost response: file already holds proposed content -> confirmed
        // by observation, never reapplied.
        match reconcile_pending(&op, "TASK-1", &expected, &proposed, &proposed, None, true) {
            Reconciliation::ObserveConfirmed(receipt) => {
                assert!(receipt.is_confirmed_with_receipt());
                assert!(receipt.reconciled);
            }
            other => panic!("expected observed confirmation, got {other:?}"),
        }
        // Existing confirmed receipt is reused as-is.
        let prior = ItemReceipt::confirmed(&op, "TASK-1", Some(expected.clone()), &proposed, false);
        match reconcile_pending(
            &op,
            "TASK-1",
            &expected,
            &proposed,
            &proposed,
            Some(&prior),
            true,
        ) {
            Reconciliation::AlreadyConfirmed(receipt) => assert_eq!(receipt, prior),
            other => panic!("expected reused confirmation, got {other:?}"),
        }
        // Still expected revision: safe to apply now.
        assert_eq!(
            reconcile_pending(&op, "TASK-1", &expected, &proposed, &expected, None, false),
            Reconciliation::ApplyNow
        );
        // Diverged without prior attempt: recoverable conflict.
        match reconcile_pending(
            &op,
            "TASK-1",
            &expected,
            &proposed,
            &"3".repeat(64),
            None,
            false,
        ) {
            Reconciliation::Conflict(receipt) => {
                assert_eq!(receipt.state, EffectState::Rejected);
                assert_eq!(receipt.code.as_deref(), Some(CODE_TASK_CHANGED));
                assert!(receipt.receipt_id.is_none());
            }
            other => panic!("expected conflict, got {other:?}"),
        }
        // Diverged with a prepared attempt: indeterminate, never guessed.
        match reconcile_pending(
            &op,
            "TASK-1",
            &expected,
            &proposed,
            &"3".repeat(64),
            None,
            true,
        ) {
            Reconciliation::Indeterminate(receipt) => {
                assert_eq!(receipt.state, EffectState::Indeterminate);
                assert!(receipt.reconciled);
                assert!(receipt.receipt_id.is_none());
            }
            other => panic!("expected indeterminate, got {other:?}"),
        }
    }
}
