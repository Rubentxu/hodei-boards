//! Evidence linked to acceptance criteria and revisions (HDB-31 / AG-03).
//!
//! A criterion's stable identity is the SHA-256 hash of its observed
//! text, never its presentation number (`#2`): renumbering keeps the
//! identity, editing one character produces a different one. Evidence
//! records bind that identity together with the task revision observed
//! at recording time, an optional code revision, the producer and
//! method that produced them, and a knowledge class:
//! `declared` (someone asserts it), `observed` (actually executed or
//! measured here), `derived` (computed from other records) or
//! `proposed` (a suggestion, never a fact).
//!
//! Four record kinds stay strictly separate (AC6): a *claim* is an
//! affirmation, *support* is evidence, an *evaluation* judges the
//! relevance of support for a criterion's scope, and an *acceptance*
//! is a human/agentic decision. A green run or a digest alone never
//! accredits scope; relevance is the evaluation's job.
//!
//! Derived support states are also distinct and never merge (AC3):
//! `verified` (really executed locally, applicable now, artifacts
//! resolve), `declared` (asserted, not checked here), `available`
//! (asserted pass whose artifacts resolve but whose execution was not
//! verified here), `not-available` (a referenced artifact does not
//! resolve), `stale` (criterion identity no longer present in the
//! current task text), `not-run`, `blocked` and `failed`. Only
//! `verified` fulfills a criterion. Adding evidence never changes the
//! task status (AC4): this module has no status mutation at all.
//!
//! Revision freshness (HDB-53) is exposed separately from that
//! derivation: every support view carries a descriptive
//! [`SupportFreshness`] comparing the record's recorded
//! `taskRevision`/`codeRevision` provenance with the revisions
//! observed now, and derives `stale-revision` only when the caller
//! explicitly demands freshness via [`FreshnessRequirement`]. By
//! default nothing degrades: renumbering or editing the task body
//! keeps the criterion identity (HDB-31) and a still-current
//! verified support keeps fulfilling, exactly as before (HDB-47).
//! A consumer that needs code- or body-fresh accreditation demands
//! it; a support whose provenance then differs (or is absent where
//! demanded) stops accrediting in current.
//!
//! Rewrite traceability (HDB-82) sits beside freshness: when the
//! caller supplies commit rewrites captured from `post-rewrite`
//! events (amend, rebase, squash), a support whose recorded
//! `codeRevision` is the origin of a captured rewrite derives
//! `needs-revalidation` instead of `verified` and fulfills nothing,
//! while the record itself stays preserved verbatim as history. A
//! rewrite the caller cannot supply proves nothing either way: with
//! no captured pairs the derivation is exactly the pre-HDB-82 one,
//! and no equivalence between commits is ever invented here.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

/// Version of the evidence record and export document shapes.
pub const EVIDENCE_SCHEMA_VERSION: u32 = 1;

mod criterion;
mod freshness;
mod revisions;
mod rewrite_pairs;

pub use criterion::{criterion_identity, is_sha256_hex, normalize_criterion_text, sha256_hex};
pub use freshness::{support_freshness, FreshnessRequirement, SupportFreshness};
pub use revisions::{
    EvaluationVerdict, EvidenceError, EvidenceRecord, ExecutionResult, KnowledgeClass, RecordKind,
    RecordOrigin, RunTermination,
};
pub use rewrite_pairs::{
    evidence_rewrite_status, parse_post_rewrite_pairs, rewrite_terminal, superseded_by,
    EvidenceRewriteStatus, RewritePair, RewritePairsParse,
};

use revisions::{is_clean_token, MAX_TEXT_FIELD_LEN};
use rewrite_pairs::rewrite_assessment;

/// Availability of one artifact locator, as resolved by the adapter
/// against the *current* destination (never presumed from a URL).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactState {
    /// The locator resolves to an existing artifact here.
    Available,
    /// The locator does not resolve here (missing file, dead path).
    Unavailable,
    /// The adapter cannot check here (for example a remote URL in
    /// the local profile); availability is not presumed.
    Unchecked,
}

/// Derived state of one support record against the current task
/// text. States are mutually exclusive and never presented merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SupportDerivedState {
    /// Pass really executed here, criterion still current, every
    /// artifact resolves. The only state that fulfills (AC3).
    Verified,
    /// Pass asserted but not executed/checked here (publication).
    Declared,
    /// Pass asserted and its artifacts resolve, but the execution
    /// itself was not verified here (for example imported).
    Available,
    /// A referenced artifact does not resolve now.
    NotAvailable,
    /// Criterion identity absent from the current text: deleted or
    /// edited. History, never a pass for the new text (AC2).
    Stale,
    /// Otherwise `verified`, but the caller demanded revision
    /// freshness (HDB-53) and the recorded `taskRevision` and/or
    /// `codeRevision` provenance differs from the demanded current
    /// revision (or is absent where demanded). Never fulfills:
    /// it accredits nothing in current, while the record itself
    /// stays preserved verbatim as history.
    StaleRevision,
    /// Otherwise `verified`, but a captured commit rewrite
    /// (HDB-82: amend, rebase or squash reported through
    /// `post-rewrite`) superseded the exact code revision this
    /// support ran against. Never fulfills: the execution spoke
    /// about a commit that no longer stands, so it needs a fresh
    /// validation against the rewritten revision. The record
    /// itself stays preserved verbatim as history.
    NeedsRevalidation,
    /// Nothing was executed.
    NotRun,
    /// Execution blocked.
    Blocked,
    /// Execution ran and failed.
    Failed,
}

impl SupportDerivedState {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "verified",
            Self::Declared => "declared",
            Self::Available => "available",
            Self::NotAvailable => "not-available",
            Self::Stale => "stale",
            Self::StaleRevision => "stale-revision",
            Self::NeedsRevalidation => "needs-revalidation",
            Self::NotRun => "not-run",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
        }
    }

    /// Whether this state fulfills the criterion. Only `verified`.
    #[must_use]
    pub const fn fulfills(self) -> bool {
        matches!(self, Self::Verified)
    }
}

/// Derives the current state of one support record.
///
/// `criterion_present` is computed by the caller from the hash set of
/// the *current* task text; `artifact_state` resolves each locator
/// against the current destination.
pub fn derive_support_state(
    record: &EvidenceRecord,
    criterion_present: bool,
    artifact_state: impl Fn(&str) -> ArtifactState,
) -> SupportDerivedState {
    if !criterion_present {
        return SupportDerivedState::Stale;
    }
    match record.result {
        Some(ExecutionResult::NotRun) => return SupportDerivedState::NotRun,
        Some(ExecutionResult::Blocked) => return SupportDerivedState::Blocked,
        Some(ExecutionResult::Fail) => return SupportDerivedState::Failed,
        Some(ExecutionResult::Pass) | None => {}
    }
    let mut all_available = !record.artifacts.is_empty();
    for locator in &record.artifacts {
        match artifact_state(locator) {
            ArtifactState::Unavailable => return SupportDerivedState::NotAvailable,
            ArtifactState::Available => {}
            ArtifactState::Unchecked => {
                all_available = false;
            }
        }
    }
    if record.result != Some(ExecutionResult::Pass) {
        return SupportDerivedState::Declared;
    }
    if record.was_executed_here() {
        return SupportDerivedState::Verified;
    }
    if all_available && !record.artifacts.is_empty() {
        return SupportDerivedState::Available;
    }
    SupportDerivedState::Declared
}

/// Derives the state of one support record, optionally demanding
/// revision freshness (HDB-53).
///
/// With `freshness = None` (or a requirement demanding nothing)
/// this is exactly [`derive_support_state`]. With a requirement, an
/// otherwise fulfilling (`verified`) support whose recorded
/// provenance does not satisfy it derives `stale-revision` instead
/// and fulfills nothing. Non-fulfilling states keep their precise
/// meaning (`declared`, `failed`, ...): freshness gates
/// accreditation only, it does not rewrite why a support was
/// already not accrediting.
pub fn derive_support_state_with_freshness(
    record: &EvidenceRecord,
    criterion_present: bool,
    artifact_state: impl Fn(&str) -> ArtifactState,
    freshness: Option<&FreshnessRequirement>,
) -> SupportDerivedState {
    derive_support_state_with_freshness_and_rewrites(
        record,
        criterion_present,
        artifact_state,
        freshness,
        &[],
    )
}

/// Derives the state of one support record, demanding freshness
/// (HDB-53) and honouring captured commit rewrites (HDB-82).
///
/// An otherwise fulfilling (`verified`) support whose recorded
/// code revision a captured rewrite superseded derives
/// `needs-revalidation` and fulfills nothing; that positive
/// knowledge of supersession wins over a satisfied freshness
/// demand. With no captured pairs touching the record this is
/// exactly [`derive_support_state_with_freshness`]. Non-fulfilling
/// states keep their precise meaning: a superseded `declared`
/// support stays `declared` (its descriptive rewrite status still
/// signals the supersession).
pub fn derive_support_state_with_freshness_and_rewrites(
    record: &EvidenceRecord,
    criterion_present: bool,
    artifact_state: impl Fn(&str) -> ArtifactState,
    freshness: Option<&FreshnessRequirement>,
    rewrites: &[RewritePair],
) -> SupportDerivedState {
    let state = derive_support_state(record, criterion_present, artifact_state);
    if !state.fulfills() {
        return state;
    }
    if evidence_rewrite_status(record, rewrites).is_superseded() {
        return SupportDerivedState::NeedsRevalidation;
    }
    match freshness {
        Some(requirement) if !requirement.is_satisfied_by(record) => {
            SupportDerivedState::StaleRevision
        }
        _ => state,
    }
}

/// Presentation state of an acceptance decision (AC7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AcceptanceConfirmation {
    /// Backed by a canonical mutation receipt recorded on the
    /// decision. The only state presented as plainly "confirmed".
    ConfirmedByReceipt,
    /// Recorded, but no canonical confirmation exists (yet). A
    /// recorded acceptance alone never closes anything.
    RecordedPending,
    /// The native task already stands in the targeted status,
    /// observed from outside (import, external edit). Shown as
    /// observed state; no receipt is invented for it.
    ObservedExternal,
    /// The criterion identity is no longer in the current text.
    /// The historical decision stays visible as history (AC7).
    Historical,
}

impl AcceptanceConfirmation {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConfirmedByReceipt => "confirmed-by-receipt",
            Self::RecordedPending => "recorded-pending",
            Self::ObservedExternal => "observed-external",
            Self::Historical => "historical",
        }
    }
}

/// Derives how an acceptance decision may be presented now.
#[must_use]
pub fn acceptance_confirmation(
    record: &EvidenceRecord,
    criterion_present: bool,
    current_status: &str,
) -> AcceptanceConfirmation {
    if !criterion_present {
        return AcceptanceConfirmation::Historical;
    }
    if record.canonical_receipt.is_some() {
        return AcceptanceConfirmation::ConfirmedByReceipt;
    }
    if record.target_status.as_deref() == Some(current_status) && record.target_status.is_some() {
        return AcceptanceConfirmation::ObservedExternal;
    }
    AcceptanceConfirmation::RecordedPending
}

fn freshness_is_unknown(freshness: &SupportFreshness) -> bool {
    *freshness == SupportFreshness::Unknown
}

fn rewrite_status_is_unknown(status: &EvidenceRewriteStatus) -> bool {
    *status == EvidenceRewriteStatus::Unknown
}

/// One support record with its derived presentation state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SupportView {
    /// The stored record, verbatim.
    pub record: EvidenceRecord,
    /// Derived state against the current text and artifacts.
    pub derived_state: SupportDerivedState,
    /// Descriptive freshness of the recorded provenance against
    /// the revisions observed for this report (HDB-53). Absent
    /// from the wire when `unknown`, so reports without comparable
    /// provenance keep their previous shape; old documents without
    /// the field still deserialize as `unknown`.
    #[serde(default, skip_serializing_if = "freshness_is_unknown")]
    pub freshness: SupportFreshness,
    /// Descriptive rewrite status of the recorded code revision
    /// against the captured rewrites this report was derived under
    /// (HDB-82). Absent from the wire when `unknown`, so reports
    /// without comparable captured rewrites keep their previous
    /// shape; old documents without the field still deserialize
    /// as `unknown`.
    #[serde(default, skip_serializing_if = "rewrite_status_is_unknown")]
    pub rewrite_status: EvidenceRewriteStatus,
    /// Terminal commit a captured rewrite chain superseded the
    /// recorded code revision with, when superseded (HDB-82).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
}

/// One acceptance decision with its presentation confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcceptanceView {
    /// The stored record, verbatim.
    pub record: EvidenceRecord,
    /// How the decision may be presented now.
    pub confirmation: AcceptanceConfirmation,
}

/// Evidence grouped under one criterion identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CriterionGroup {
    /// Stable criterion identity (SHA-256 of normalized text).
    pub criterion_hash: String,
    /// Text snapshot from the newest record bound to this identity
    /// (or the current text for current criteria).
    pub criterion_text: String,
    /// Current presentation number, when the identity is present in
    /// the current text. Absent for historical groups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_index: Option<u32>,
    /// Support records with derived states.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supports: Vec<SupportView>,
    /// Affirmation records. Claims never fulfill by themselves.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub claims: Vec<EvidenceRecord>,
    /// Relevance evaluations over the supports above.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evaluations: Vec<EvidenceRecord>,
    /// Acceptance decisions bound to this identity.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub acceptances: Vec<AcceptanceView>,
    /// True only when a `verified` pass support applies now.
    pub fulfilled_by_verified_support: bool,
}

/// Full evidence report for one task: current criteria plus the
/// historical identities no longer in the text (AC2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceReport {
    /// Visible task identifier.
    pub task_id: String,
    /// Current observed task-file revision, when readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_revision: Option<String>,
    /// Current observed code revision supplied by the caller
    /// context (HDB-53), when known. Absent when this caller does
    /// not observe one: no code revision is ever presumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_code_revision: Option<String>,
    /// Freshness this report was derived under, when the caller
    /// demanded any (HDB-53). Absent for the default derivation,
    /// whose states are exactly the pre-HDB-53 ones.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_freshness: Option<FreshnessRequirement>,
    /// Captured commit rewrites this report was derived under
    /// (HDB-82), when the caller supplied any. Absent for the
    /// default derivation, whose states are exactly the
    /// pre-HDB-82 ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rewrites: Vec<RewritePair>,
    /// Current native task status, observed verbatim. Evidence
    /// never writes it (AC4).
    pub task_status: String,
    /// One group per criterion identity in the current text, in
    /// presentation order.
    pub criteria: Vec<CriterionGroup>,
    /// Groups whose identity left the text (deleted or edited),
    /// preserved as history and never reassigned (AC2/AC7).
    pub historical: Vec<CriterionGroup>,
}

/// One criterion of the current task text handed to derivation:
/// presentation index plus observed text (hash recomputed inside).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentCriterion {
    /// Presentation number in the current text.
    pub index: u32,
    /// Observed criterion text.
    pub text: String,
}

/// Builds the full report from the *current* task text and the
/// stored records. Identities are recomputed from the observed text
/// on every call: no cache can carry a stale hash (AC1).
///
/// This is the default derivation (HDB-31/HDB-47): no freshness is
/// demanded, so derived states and fulfillment are exactly the
/// pre-HDB-53 ones. Each support still carries its descriptive
/// [`SupportFreshness`] against `task_revision` (no current code
/// revision is observed here).
pub fn build_report(
    task_id: &str,
    task_revision: Option<String>,
    task_status: &str,
    current: &[CurrentCriterion],
    records: &[EvidenceRecord],
    artifact_state: impl Fn(&str) -> ArtifactState,
) -> EvidenceReport {
    build_report_with_freshness(
        task_id,
        task_revision,
        task_status,
        current,
        records,
        artifact_state,
        None,
        None,
    )
}

/// Builds the full report optionally demanding revision freshness
/// and observing a current code revision (HDB-53).
///
/// `current_code_revision` is the code revision observed now by
/// the caller context (never presumed); when it is `None` but the
/// requirement demands a code revision, the demanded value is the
/// observed current one. The requirement, when it demands any
/// dimension, gates accreditation only: an otherwise verified
/// support with differing or absent demanded provenance derives
/// `stale-revision` and fulfills nothing. Passing `None` (or a
/// vacuous requirement) reproduces [`build_report`] states.
#[allow(clippy::too_many_arguments)]
pub fn build_report_with_freshness(
    task_id: &str,
    task_revision: Option<String>,
    task_status: &str,
    current: &[CurrentCriterion],
    records: &[EvidenceRecord],
    artifact_state: impl Fn(&str) -> ArtifactState,
    current_code_revision: Option<String>,
    freshness: Option<&FreshnessRequirement>,
) -> EvidenceReport {
    build_report_with_freshness_and_rewrites(
        task_id,
        task_revision,
        task_status,
        current,
        records,
        artifact_state,
        current_code_revision,
        freshness,
        &[],
    )
}

/// Builds the full report optionally demanding revision freshness
/// (HDB-53), observing a current code revision, and honouring
/// captured commit rewrites (HDB-82).
///
/// `rewrites` are the origin/destination pairs captured from
/// `post-rewrite` events (amend, rebase, squash) known to the
/// caller; this pure layer invents none. A support whose recorded
/// code revision a captured chain superseded derives
/// `needs-revalidation`, fulfills nothing, and keeps its record
/// verbatim as history. Passing no rewrites reproduces
/// [`build_report_with_freshness`] exactly.
#[allow(clippy::too_many_arguments)]
pub fn build_report_with_freshness_and_rewrites(
    task_id: &str,
    task_revision: Option<String>,
    task_status: &str,
    current: &[CurrentCriterion],
    records: &[EvidenceRecord],
    artifact_state: impl Fn(&str) -> ArtifactState,
    current_code_revision: Option<String>,
    freshness: Option<&FreshnessRequirement>,
    rewrites: &[RewritePair],
) -> EvidenceReport {
    let current_code_revision =
        current_code_revision.or_else(|| freshness.and_then(|req| req.code_revision.clone()));
    let required_freshness = freshness
        .filter(|requirement| requirement.requires_any())
        .cloned();
    let mut by_hash: BTreeMap<String, CriterionGroup> = BTreeMap::new();
    let mut current_hashes: BTreeSet<String> = BTreeSet::new();
    for criterion in current {
        let hash = criterion_identity(&criterion.text);
        current_hashes.insert(hash.clone());
        by_hash
            .entry(hash.clone())
            .or_insert_with(|| CriterionGroup {
                criterion_hash: hash.clone(),
                criterion_text: criterion.text.clone(),
                current_index: Some(criterion.index),
                supports: Vec::new(),
                claims: Vec::new(),
                evaluations: Vec::new(),
                acceptances: Vec::new(),
                fulfilled_by_verified_support: false,
            })
            .current_index = Some(criterion.index);
    }
    let mut ordered_records: Vec<&EvidenceRecord> = records.iter().collect();
    ordered_records.sort_by(|left, right| {
        left.recorded_at
            .cmp(&right.recorded_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    for record in ordered_records {
        let present = current_hashes.contains(&record.criterion_hash);
        let group = by_hash
            .entry(record.criterion_hash.clone())
            .or_insert_with(|| CriterionGroup {
                criterion_hash: record.criterion_hash.clone(),
                criterion_text: normalize_criterion_text(&record.criterion_text),
                current_index: None,
                supports: Vec::new(),
                claims: Vec::new(),
                evaluations: Vec::new(),
                acceptances: Vec::new(),
                fulfilled_by_verified_support: false,
            });
        if group.current_index.is_none() {
            group.criterion_text = normalize_criterion_text(&record.criterion_text);
        }
        match record.kind {
            RecordKind::Support => {
                let state = derive_support_state_with_freshness_and_rewrites(
                    record,
                    present,
                    &artifact_state,
                    required_freshness.as_ref(),
                    rewrites,
                );
                if present && state.fulfills() {
                    group.fulfilled_by_verified_support = true;
                }
                let (rewrite_status, superseded_by) = rewrite_assessment(record, rewrites);
                group.supports.push(SupportView {
                    record: record.clone(),
                    derived_state: state,
                    freshness: support_freshness(
                        record,
                        task_revision.as_deref(),
                        current_code_revision.as_deref(),
                    ),
                    rewrite_status,
                    superseded_by,
                });
            }
            RecordKind::Claim => group.claims.push(record.clone()),
            RecordKind::Evaluation => group.evaluations.push(record.clone()),
            RecordKind::Acceptance => group.acceptances.push(AcceptanceView {
                record: record.clone(),
                confirmation: acceptance_confirmation(record, present, task_status),
            }),
        }
    }
    let mut criteria = Vec::new();
    for criterion in current {
        let hash = criterion_identity(&criterion.text);
        if let Some(group) = by_hash.remove(&hash) {
            criteria.push(group);
        }
    }
    let historical: Vec<CriterionGroup> = by_hash.into_values().collect();
    EvidenceReport {
        task_id: task_id.to_string(),
        task_revision,
        current_code_revision,
        required_freshness,
        rewrites: rewrites.to_vec(),
        task_status: task_status.to_string(),
        criteria,
        historical,
    }
}

/// Portable export document for one task's evidence records (AC5).
///
/// The shape reuses the portable-reference discipline of EXT-01
/// (HDB-8): identities and locators travel, operational authority
/// does not. Availability is never carried by the document; the
/// destination re-resolves every locator and criterion identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceExport {
    /// Export format version.
    pub schema_version: u32,
    /// Visible task identifier in the origin project.
    pub task_id: String,
    /// Origin source identifier, when the exporter knows one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    /// Export instant, Unix seconds.
    pub exported_at: i64,
    /// The task's records, verbatim.
    pub records: Vec<EvidenceRecord>,
}

impl EvidenceExport {
    /// Validates version, task binding and every record.
    pub fn validate(&self) -> Result<(), EvidenceError> {
        if self.schema_version != EVIDENCE_SCHEMA_VERSION {
            return Err(EvidenceError::UnsupportedVersion(self.schema_version));
        }
        if !is_clean_token(&self.task_id, MAX_TEXT_FIELD_LEN) {
            return Err(EvidenceError::InvalidField("taskId"));
        }
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for record in &self.records {
            record.validate()?;
            if record.task_id != self.task_id {
                return Err(EvidenceError::InvalidField("records.taskId"));
            }
            if !seen.insert(record.id.as_str()) {
                return Err(EvidenceError::InvalidField("records.id"));
            }
        }
        Ok(())
    }
}

/// Checks that every id in `references` exists in `known_ids`.
/// Fails closed: an acceptance or claim over unknown support is
/// refused instead of being silently downgraded (AC6).
pub fn validate_references(
    references: &[String],
    known_ids: &BTreeSet<String>,
) -> Result<(), EvidenceError> {
    let unknown: Vec<String> = references
        .iter()
        .filter(|reference| !known_ids.contains(reference.as_str()))
        .cloned()
        .collect();
    if unknown.is_empty() {
        Ok(())
    } else {
        Err(EvidenceError::UnknownReferences(unknown))
    }
}

#[cfg(test)]
mod tests;
