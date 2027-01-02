//! Anchored review loop (HDB-375 / R12-REVIEW): opening a review
//! over one task revision, assembling the package a reviewer
//! needs, and recording an attributed verdict that expires as
//! soon as the anchored revision moves.
//!
//! The model here is pure. A [`ReviewAnchor`] pins one task
//! incarnation to the exact task-file revision, the code
//! revision observed at opening, and the identity (index plus
//! observed-text hash) of every acceptance criterion. Freshness
//! is always derived by comparing a stored anchor with the
//! anchor observed now ([`assess_freshness`]): stored sessions
//! and verdicts are immutable history, exactly like evidence
//! records, and no stored byte is rewritten when a revision
//! moves. A verdict whose anchor no longer matches is presented
//! as stale and never authorizes closure; even a current
//! approval only *authorizes* — and only while the sealed
//! package carries no open blocker (see
//! [`ReviewVerdictView::authorizes_close`]) — and never closes
//! the task by itself.
//!
//! The review package is a projection over the dossier planes
//! (native criteria, observed executions and receipts, open
//! questions, interventions and coverage), not a second dossier:
//! it carries record and receipt identities with their derived
//! states, never notes, outputs or payloads, so a portable
//! export contains no secret-bearing field by construction. Its
//! [`ReviewPackage::fingerprint`] is the SHA-256 of the package
//! document with the fingerprint cleared, serialized
//! canonically with object keys sorted at every level, so any
//! holder can recompute and verify it offline regardless of
//! key order in the exported document or of the
//! `preserve_order` feature a given build enables.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::{is_sha256_hex, sha256_hex};

/// Schema version of review records and packages.
pub const REVIEW_SCHEMA_VERSION: u32 = 1;

/// Typed failure of a review transition or record validation.
/// Each variant owns one stable machine code shared by every
/// surface (CLI, MCP and local API).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewError {
    /// The acting principal is missing or malformed. An
    /// unauthorized actor can neither open nor dictate.
    InvalidActor,
    /// The verdict reason is missing, oversized or carries
    /// control characters.
    InvalidReason,
    /// The verdict value is not `approve` or `request-changes`.
    InvalidVerdict,
    /// An undecided review already anchors the current revision.
    DuplicateOpen,
    /// No undecided review exists to dictate over.
    NoOpenReview,
    /// The undecided review anchors an older or uncomparable
    /// revision; a fresh review must be opened first.
    StaleAnchor,
    /// The targeted review already carries a verdict.
    DuplicateVerdict,
    /// A stored record fails hygiene validation.
    InvalidRecord(String),
}

impl ReviewError {
    /// Stable machine code shared by CLI, MCP and the local API.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidActor => "REVIEW_INVALID_ACTOR",
            Self::InvalidReason => "REVIEW_INVALID_REASON",
            Self::InvalidVerdict => "REVIEW_INVALID_VERDICT",
            Self::DuplicateOpen => "REVIEW_DUPLICATE_OPEN",
            Self::NoOpenReview => "REVIEW_NO_OPEN",
            Self::StaleAnchor => "REVIEW_STALE_ANCHOR",
            Self::DuplicateVerdict => "REVIEW_DUPLICATE_VERDICT",
            Self::InvalidRecord(_) => "REVIEW_INVALID_RECORD",
        }
    }
}

impl fmt::Display for ReviewError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidActor => {
                formatter.write_str("actor is required and must be a valid declared principal")
            }
            Self::InvalidReason => formatter.write_str(
                "reason is required (at most 512 chars, no control characters)",
            ),
            Self::InvalidVerdict => {
                formatter.write_str("verdict must be approve or request-changes")
            }
            Self::DuplicateOpen => formatter
                .write_str("a review is already open at the current revision"),
            Self::NoOpenReview => formatter.write_str("no open review to dictate over"),
            Self::StaleAnchor => formatter.write_str(
                "the open review anchors a previous or uncomparable revision; open a fresh review first",
            ),
            Self::DuplicateVerdict => {
                formatter.write_str("the open review already carries a verdict")
            }
            Self::InvalidRecord(field) => {
                write!(formatter, "invalid review record: {field}")
            }
        }
    }
}

impl std::error::Error for ReviewError {}

/// Review verdict over the anchored revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewVerdict {
    /// Approval of the anchored revision.
    Approve,
    /// Changes are requested before the revision can stand.
    RequestChanges,
}

impl ReviewVerdict {
    /// Parses the surface spellings: `approve` (alias
    /// `approved`) and `request-changes` (alias
    /// `request_changes`).
    pub fn parse(value: &str) -> Result<Self, ReviewError> {
        match value.trim() {
            "approve" | "approved" => Ok(Self::Approve),
            "request-changes" | "request_changes" => Ok(Self::RequestChanges),
            _ => Err(ReviewError::InvalidVerdict),
        }
    }

    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::RequestChanges => "request-changes",
        }
    }
}

/// One criterion identity inside an anchor: presentation index
/// at anchoring time plus the SHA-256 of its observed text. The
/// hash, never the index alone, is the identity a verdict binds
/// to, so changing a criterion text invalidates the verdict
/// even when no code revision is comparably known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CriterionAnchor {
    /// 1-based presentation index at anchoring time.
    pub index: u32,
    /// SHA-256 hex of the observed criterion text.
    pub hash: String,
}

/// Exact point a review session or verdict speaks about: one
/// task incarnation at one task-file revision, one code
/// revision when the origin knows it, and the criterion
/// identities in force.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewAnchor {
    /// Visible task identifier.
    pub task_id: String,
    /// Account of the task identity.
    pub account: String,
    /// Source identifier of the task identity.
    pub source_id: String,
    /// Persisted incarnation, when the origin carries one.
    pub incarnation: Option<String>,
    /// SHA-256 hex of the canonical task file bytes.
    pub task_revision: String,
    /// Code revision observed at anchoring (git HEAD), when known.
    pub code_revision: Option<String>,
    /// Criterion identities in force, in presentation order.
    pub criteria: Vec<CriterionAnchor>,
}

fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn valid_code_revision(value: &str) -> bool {
    (40..=64).contains(&value.len())
        && value
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

/// Defensive actor hygiene for stored records. Surfaces
/// validate the acting principal through their own verified
/// channel first; this check keeps stored history ownable.
pub fn valid_review_actor(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

impl ReviewAnchor {
    /// Digest over the anchored criterion identities, in order.
    /// Two anchors over the same texts digest equally even when
    /// unrelated file bytes moved around them.
    #[must_use]
    pub fn criteria_digest(&self) -> String {
        let mut material = String::new();
        for criterion in &self.criteria {
            material.push_str(&criterion.index.to_string());
            material.push(':');
            material.push_str(&criterion.hash);
            material.push('\n');
        }
        sha256_hex(material.as_bytes())
    }

    /// Hygiene validation of one anchor.
    pub fn validate(&self) -> Result<(), ReviewError> {
        if self.task_id.is_empty() || self.task_id.chars().any(char::is_control) {
            return Err(ReviewError::InvalidRecord("anchor.taskId".to_string()));
        }
        if !valid_token(&self.account) || !valid_token(&self.source_id) {
            return Err(ReviewError::InvalidRecord("anchor.identity".to_string()));
        }
        if self
            .incarnation
            .as_deref()
            .is_some_and(|value| !valid_token(value))
        {
            return Err(ReviewError::InvalidRecord("anchor.incarnation".to_string()));
        }
        if !is_sha256_hex(&self.task_revision) {
            return Err(ReviewError::InvalidRecord(
                "anchor.taskRevision".to_string(),
            ));
        }
        if self
            .code_revision
            .as_deref()
            .is_some_and(|value| !valid_code_revision(value))
        {
            return Err(ReviewError::InvalidRecord(
                "anchor.codeRevision".to_string(),
            ));
        }
        for criterion in &self.criteria {
            if criterion.index == 0 || !is_sha256_hex(&criterion.hash) {
                return Err(ReviewError::InvalidRecord("anchor.criteria".to_string()));
            }
        }
        Ok(())
    }
}

/// Derived freshness state of a stored anchor against the
/// anchor observed now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FreshnessState {
    /// Every anchored dimension still matches the current one
    /// (a code revision unknown on both sides compares equal
    /// and is declared in the package limits).
    Current,
    /// At least one known dimension moved: the verdict no
    /// longer speaks about the current revision.
    Stale,
    /// No known dimension moved, but a dimension cannot be
    /// compared (code revision known on exactly one side), so
    /// currency is not proven and nothing is authorized.
    Unknown,
}

/// Freshness verdict plus the stable reason codes behind it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreshnessAssessment {
    /// Derived state.
    pub state: FreshnessState,
    /// Stable reason codes: `task_revision_changed`,
    /// `code_revision_changed`, `code_revision_uncomparable`,
    /// `criteria_changed`, `incarnation_changed` or
    /// `identity_changed`.
    pub reasons: Vec<String>,
}

/// Compares a stored anchor with the anchor observed now.
/// Criterion identities are compared independently of both
/// revisions, so editing a criterion invalidates reuse even
/// when no repository is linked and no code revision is known.
#[must_use]
pub fn assess_freshness(anchor: &ReviewAnchor, current: &ReviewAnchor) -> FreshnessAssessment {
    let mut reasons: Vec<String> = Vec::new();
    let mut stale = false;
    let mut unknown = false;
    if anchor.task_id != current.task_id
        || anchor.account != current.account
        || anchor.source_id != current.source_id
    {
        stale = true;
        reasons.push("identity_changed".to_string());
    }
    if anchor.incarnation != current.incarnation {
        stale = true;
        reasons.push("incarnation_changed".to_string());
    }
    if anchor.task_revision != current.task_revision {
        stale = true;
        reasons.push("task_revision_changed".to_string());
    }
    if anchor.criteria != current.criteria {
        stale = true;
        reasons.push("criteria_changed".to_string());
    }
    match (&anchor.code_revision, &current.code_revision) {
        (Some(anchored), Some(observed)) if anchored != observed => {
            stale = true;
            reasons.push("code_revision_changed".to_string());
        }
        (None, Some(_)) | (Some(_), None) => {
            unknown = true;
            reasons.push("code_revision_uncomparable".to_string());
        }
        _ => {}
    }
    let state = if stale {
        FreshnessState::Stale
    } else if unknown {
        FreshnessState::Unknown
    } else {
        FreshnessState::Current
    };
    FreshnessAssessment { state, reasons }
}

/// One criterion inside the anchored review package, with the
/// evidence summary the dossier plane derived for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageCriterion {
    /// Presentation index at anchoring time.
    pub index: u32,
    /// SHA-256 hex of the observed text.
    pub hash: String,
    /// Observed criterion text.
    pub text: String,
    /// Whether the native item is checked.
    pub checked: bool,
    /// Whether verified support currently fulfills it.
    pub fulfilled_by_verified_support: bool,
    /// Evidence record identities bound to this criterion.
    pub support_record_ids: Vec<String>,
    /// Declared gaps for this criterion.
    pub gaps: Vec<PackageGap>,
}

/// One declared evidence gap of a criterion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageGap {
    /// Stable gap code.
    pub code: String,
    /// Human-readable explanation.
    pub explanation: String,
}

/// One evidence support projected into the package: identity
/// plus derived state and freshness against the anchored
/// revisions. Record notes, commands and outputs never enter
/// the package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageEvidence {
    /// Evidence record identity.
    pub record_id: String,
    /// Criterion identity the record binds to.
    pub criterion_hash: String,
    /// Derived support state (`verified`, `declared`, ...).
    pub derived_state: String,
    /// Freshness against the anchored revisions (`current`,
    /// `stale-task-revision`, ...).
    pub freshness: String,
}

/// One observed execution receipt projected into the package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageReceipt {
    /// Execution request identity.
    pub request_id: String,
    /// Receipt identity.
    pub receipt_id: String,
    /// Receipt verdict label.
    pub verdict: String,
    /// Receipt result label, when recorded.
    pub result: Option<String>,
    /// Task revision the receipt speaks about.
    pub task_revision: String,
    /// Issuance instant, Unix seconds.
    pub issued_at_unix: i64,
}

/// One still-open task question at anchoring time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageQuestion {
    /// 1-based question index.
    pub index: u32,
    /// Creation date as stored on the task.
    pub created_date: String,
}

/// One dossier intervention presented as a conflict to look at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageConflict {
    /// Dossier intervention identity.
    pub id: String,
    /// Intervention kind.
    pub kind: String,
    /// Stable cause code.
    pub cause_code: String,
    /// Human-readable cause.
    pub cause: String,
    /// Declared next action.
    pub next_action: String,
    /// Criterion identity the conflict binds to, when any.
    pub criterion_hash: Option<String>,
    /// Revision the intervention was derived at, when known.
    pub revision: Option<String>,
}

/// One coverage dimension the package could not fully prove,
/// stated instead of silently absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageLimit {
    /// Coverage dimension (`evidence`, `executions`, ...).
    pub dimension: String,
    /// Declared status (`unknown`, `partial`, ...).
    pub status: String,
    /// Optional declared detail (for example a withheld count).
    pub detail: Option<String>,
}

/// The observable change at anchoring time: revisions, checked
/// progress and the capped worktree change list. There is no
/// pull-request diff in the local profile; this is the honest
/// local substitute, derived from the same git probe that
/// anchors the code revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PackageChange {
    /// Native task status at anchoring time.
    pub task_status: String,
    /// Task-file revision (mirrors the anchor).
    pub task_revision: String,
    /// Code revision (mirrors the anchor), when known.
    pub code_revision: Option<String>,
    /// Whether the project worktree was dirty, when probed.
    pub worktree_dirty: Option<bool>,
    /// Changed worktree paths, capped by the collector.
    pub changed_files: Vec<String>,
    /// Whether the changed-file list was truncated at the cap.
    pub changed_files_truncated: bool,
    /// Checked criteria count.
    pub criteria_checked: usize,
    /// Total criteria count.
    pub criteria_total: usize,
}

/// Inputs of [`build_package`]: the dossier projection the
/// adapter collected for one anchoring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewPackageInput {
    /// Anchor the package speaks about.
    pub anchor: ReviewAnchor,
    /// Actor opening the review.
    pub opened_by: String,
    /// Opening instant, Unix seconds.
    pub opened_at_unix: i64,
    /// Criteria with evidence summaries.
    pub criteria: Vec<PackageCriterion>,
    /// Evidence supports with derived freshness.
    pub evidence: Vec<PackageEvidence>,
    /// Observed execution receipts.
    pub receipts: Vec<PackageReceipt>,
    /// Still-open questions.
    pub open_questions: Vec<PackageQuestion>,
    /// Conflicts (dossier interventions).
    pub conflicts: Vec<PackageConflict>,
    /// Declared coverage limits.
    pub limits: Vec<PackageLimit>,
    /// Observable change at anchoring.
    pub change: PackageChange,
}

/// Portable, fingerprint-sealed snapshot of what a reviewer
/// must look at, captured when the review opens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewPackage {
    /// Schema version.
    pub schema_version: u32,
    /// Visible task identifier.
    pub task_id: String,
    /// Anchor the package speaks about.
    pub anchor: ReviewAnchor,
    /// Actor that opened the review.
    pub opened_by: String,
    /// Opening instant, Unix seconds.
    pub opened_at_unix: i64,
    /// Criteria with evidence summaries.
    pub criteria: Vec<PackageCriterion>,
    /// Evidence supports with derived freshness.
    pub evidence: Vec<PackageEvidence>,
    /// Observed execution receipts.
    pub receipts: Vec<PackageReceipt>,
    /// Still-open questions.
    pub open_questions: Vec<PackageQuestion>,
    /// Conflicts (dossier interventions).
    pub conflicts: Vec<PackageConflict>,
    /// Declared coverage limits.
    pub limits: Vec<PackageLimit>,
    /// Observable change at anchoring.
    pub change: PackageChange,
    /// SHA-256 of this document with the fingerprint cleared.
    pub fingerprint: String,
}

/// Builds a package and seals it with its fingerprint.
#[must_use]
pub fn build_package(input: ReviewPackageInput) -> ReviewPackage {
    let mut package = ReviewPackage {
        schema_version: REVIEW_SCHEMA_VERSION,
        task_id: input.anchor.task_id.clone(),
        anchor: input.anchor,
        opened_by: input.opened_by,
        opened_at_unix: input.opened_at_unix,
        criteria: input.criteria,
        evidence: input.evidence,
        receipts: input.receipts,
        open_questions: input.open_questions,
        conflicts: input.conflicts,
        limits: input.limits,
        change: input.change,
        fingerprint: String::new(),
    };
    package.fingerprint = cover_fingerprint(&package);
    package
}

/// Canonical form of a JSON document for fingerprinting:
/// object keys sorted at every level, arrays kept in order.
/// Sorting explicitly (instead of relying on the map order
/// `serde_json::to_value` happens to produce) makes the digest
/// identical whether the build enables `preserve_order`
/// (insertion order, as the full workspace unifies through
/// transitive dependencies) or not (sorted BTreeMap), and
/// identical to what an external verifier computing over
/// key-sorted JSON obtains.
fn canonical_value(value: serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Object(map) => {
            let mut entries: Vec<(String, serde_json::Value)> = map
                .into_iter()
                .map(|(key, entry)| (key, canonical_value(entry)))
                .collect();
            entries.sort_by(|left, right| left.0.cmp(&right.0));
            let mut sorted = serde_json::Map::new();
            for (key, entry) in entries {
                sorted.insert(key, entry);
            }
            serde_json::Value::Object(sorted)
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.into_iter().map(canonical_value).collect())
        }
        other => other,
    }
}

fn cover_fingerprint(package: &ReviewPackage) -> String {
    let mut cleared = package.clone();
    cleared.fingerprint = String::new();
    let document = canonical_value(
        serde_json::to_value(&cleared).unwrap_or(serde_json::Value::Null),
    );
    sha256_hex(document.to_string().as_bytes())
}

/// Recomputes the fingerprint of a package and compares it
/// with the sealed one. Any tampered or truncated field fails.
#[must_use]
pub fn verify_package(package: &ReviewPackage) -> bool {
    is_sha256_hex(&package.fingerprint) && cover_fingerprint(package) == package.fingerprint
}

fn valid_record_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// One opened review round: immutable anchor plus the package
/// captured at opening.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewSessionRecord {
    /// Session identity (`rev-<sequence>` minted by the store).
    pub id: String,
    /// Visible task identifier (mirrors the anchor).
    pub task_id: String,
    /// Anchor the round speaks about.
    pub anchor: ReviewAnchor,
    /// Actor that opened the round.
    pub opened_by: String,
    /// Opening instant, Unix seconds.
    pub opened_at_unix: i64,
    /// Package captured at opening.
    pub package: ReviewPackage,
}

impl ReviewSessionRecord {
    /// Hygiene validation of one stored session.
    pub fn validate(&self) -> Result<(), ReviewError> {
        if !valid_record_id(&self.id) {
            return Err(ReviewError::InvalidRecord("session.id".to_string()));
        }
        self.anchor.validate()?;
        if self.anchor.task_id != self.task_id || self.package.task_id != self.task_id {
            return Err(ReviewError::InvalidRecord("session.taskId".to_string()));
        }
        if self.package.anchor != self.anchor {
            return Err(ReviewError::InvalidRecord("session.anchor".to_string()));
        }
        if !valid_review_actor(&self.opened_by) {
            return Err(ReviewError::InvalidRecord("session.openedBy".to_string()));
        }
        Ok(())
    }
}

/// One recorded verdict over an opened round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewVerdictRecord {
    /// Verdict identity (`verdict-<sequence>` minted by the store).
    pub id: String,
    /// Session identity the verdict dictates over.
    pub session_id: String,
    /// Visible task identifier (mirrors the anchor).
    pub task_id: String,
    /// Anchor copied from the dictated session at recording time.
    pub anchor: ReviewAnchor,
    /// Dictating actor.
    pub actor: String,
    /// Approval or change request.
    pub verdict: ReviewVerdict,
    /// Declared motive.
    pub reason: String,
    /// Recording instant, Unix seconds.
    pub recorded_at_unix: i64,
}

/// Maximum verdict reason length, in chars.
pub const REVIEW_REASON_MAX_CHARS: usize = 512;

impl ReviewVerdictRecord {
    /// Hygiene validation of one stored verdict.
    pub fn validate(&self) -> Result<(), ReviewError> {
        if !valid_record_id(&self.id) || !valid_record_id(&self.session_id) {
            return Err(ReviewError::InvalidRecord("verdict.identity".to_string()));
        }
        self.anchor.validate()?;
        if self.anchor.task_id != self.task_id {
            return Err(ReviewError::InvalidRecord("verdict.taskId".to_string()));
        }
        if !valid_review_actor(&self.actor) {
            return Err(ReviewError::InvalidActor);
        }
        let reason = self.reason.trim();
        if reason.is_empty()
            || reason.chars().count() > REVIEW_REASON_MAX_CHARS
            || reason.chars().any(char::is_control)
        {
            return Err(ReviewError::InvalidReason);
        }
        Ok(())
    }
}

/// Whether a new round may open at `current`: no undecided
/// session may already anchor the current revision. A decided
/// round never blocks the next one, and an undecided stale
/// round stays as history while a fresh one opens.
pub fn check_open_allowed(
    sessions: &[ReviewSessionRecord],
    verdicts: &[ReviewVerdictRecord],
    current: &ReviewAnchor,
) -> Result<(), ReviewError> {
    for session in sessions {
        let decided = verdicts.iter().any(|v| v.session_id == session.id);
        if !decided && assess_freshness(&session.anchor, current).state == FreshnessState::Current {
            return Err(ReviewError::DuplicateOpen);
        }
    }
    Ok(())
}

/// Selects the session a verdict may dictate over: the latest
/// undecided round, only while its anchor is still current.
/// Appeals to a stale or uncomparable anchor fail closed so a
/// fresh package is reviewed instead of reusing an expired one.
pub fn check_verdict_allowed(
    sessions: &[ReviewSessionRecord],
    verdicts: &[ReviewVerdictRecord],
    current: &ReviewAnchor,
) -> Result<String, ReviewError> {
    let undecided: Vec<&ReviewSessionRecord> = sessions
        .iter()
        .filter(|session| !verdicts.iter().any(|v| v.session_id == session.id))
        .collect();
    let Some(latest) = undecided.last() else {
        return Err(if sessions.is_empty() {
            ReviewError::NoOpenReview
        } else {
            ReviewError::DuplicateVerdict
        });
    };
    match assess_freshness(&latest.anchor, current).state {
        FreshnessState::Current => Ok(latest.id.clone()),
        FreshnessState::Stale | FreshnessState::Unknown => Err(ReviewError::StaleAnchor),
    }
}

/// Derived state of one stored session against the current anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewSessionState {
    /// No verdict recorded yet.
    Open,
    /// A verdict is recorded; freshness still derives.
    Decided,
}

/// Presentation of one session: stored identity plus derived
/// state and freshness. The package itself is not repeated
/// here; its fingerprint names the sealed snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewSessionView {
    /// Session identity.
    pub id: String,
    /// Anchor the round speaks about.
    pub anchor: ReviewAnchor,
    /// Actor that opened the round.
    pub opened_by: String,
    /// Opening instant, Unix seconds.
    pub opened_at_unix: i64,
    /// Derived state.
    pub state: ReviewSessionState,
    /// Derived freshness against the current anchor.
    pub freshness: FreshnessState,
    /// Stable freshness reason codes.
    pub stale_reasons: Vec<String>,
    /// Verdict identity, when decided.
    pub verdict_id: Option<String>,
    /// Fingerprint of the sealed opening package.
    pub package_fingerprint: String,
}

/// Presentation of one stored verdict with derived freshness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewVerdictView {
    /// Verdict identity.
    pub id: String,
    /// Session identity dictated over.
    pub session_id: String,
    /// Anchor copied at recording time.
    pub anchor: ReviewAnchor,
    /// Dictating actor.
    pub actor: String,
    /// Approval or change request.
    pub verdict: ReviewVerdict,
    /// Declared motive.
    pub reason: String,
    /// Recording instant, Unix seconds.
    pub recorded_at_unix: i64,
    /// Derived freshness against the current anchor.
    pub freshness: FreshnessState,
    /// Stable freshness reason codes.
    pub stale_reasons: Vec<String>,
    /// Whether this verdict currently authorizes closure: an
    /// approval over a still-current anchor whose sealed
    /// package carries no open blocker. Blockers are exactly
    /// what the sealed package itself models: still-open
    /// questions, package conflicts other than historical
    /// `evidence-stale` entries (stale evidence of a superseded
    /// criterion text accredits nothing new, but current
    /// fulfillment is modeled separately and history never
    /// blocks by itself), and criteria that are unchecked or
    /// not fulfilled by verified support. Declared coverage
    /// limits and criterion gaps are explanatory and never
    /// block by themselves. Gates not modeled in the package
    /// (dependency readiness, claims, coverage limits) stay
    /// out of this signal; the name is scoped to freshness,
    /// verdict and modeled blockers. A stale or unknown
    /// approval never authorizes, a verdict whose session
    /// package is missing never authorizes, and even an
    /// authorizing approval never closes the task by itself.
    pub authorizes_close: bool,
}

/// Full review consultation for one task: current anchor plus
/// every stored round and verdict with derived states.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewShow {
    /// Schema version.
    pub schema_version: u32,
    /// Visible task identifier.
    pub task_id: String,
    /// Anchor observed at consultation time.
    pub current_anchor: ReviewAnchor,
    /// Stored sessions in recording order, with derived states.
    pub sessions: Vec<ReviewSessionView>,
    /// Stored verdicts in recording order, with derived states.
    pub verdicts: Vec<ReviewVerdictView>,
    /// Fingerprint of the latest session package, when any.
    pub latest_package_fingerprint: Option<String>,
}

/// Whether a sealed package still carries an open blocker,
/// derived only from fields the package itself models: open
/// questions, conflicts other than historical `evidence-stale`
/// entries, and criteria unchecked or without verified
/// support. Unknown future conflict kinds fail closed (they
/// block); only the historical stale-evidence kind is exempt,
/// because it stays in the tray forever for a superseded
/// criterion text while current fulfillment is modeled by the
/// current criteria and their own pending conflicts.
fn package_has_open_blockers(package: &ReviewPackage) -> bool {
    !package.open_questions.is_empty()
        || package
            .conflicts
            .iter()
            .any(|conflict| conflict.kind != crate::INTERVENTION_EVIDENCE_STALE)
        || package
            .criteria
            .iter()
            .any(|criterion| !criterion.checked || !criterion.fulfilled_by_verified_support)
}

/// Derives the consultation view from stored records and the
/// anchor observed now. Pure: stored history is never mutated.
#[must_use]
pub fn build_show(
    current: ReviewAnchor,
    sessions: &[ReviewSessionRecord],
    verdicts: &[ReviewVerdictRecord],
) -> ReviewShow {
    let task_id = current.task_id.clone();
    let session_views = sessions
        .iter()
        .map(|session| {
            let verdict = verdicts.iter().find(|v| v.session_id == session.id);
            let assessment = assess_freshness(&session.anchor, &current);
            ReviewSessionView {
                id: session.id.clone(),
                anchor: session.anchor.clone(),
                opened_by: session.opened_by.clone(),
                opened_at_unix: session.opened_at_unix,
                state: if verdict.is_some() {
                    ReviewSessionState::Decided
                } else {
                    ReviewSessionState::Open
                },
                freshness: assessment.state,
                stale_reasons: assessment.reasons,
                verdict_id: verdict.map(|v| v.id.clone()),
                package_fingerprint: session.package.fingerprint.clone(),
            }
        })
        .collect();
    let verdict_views = verdicts
        .iter()
        .map(|verdict| {
            let assessment = assess_freshness(&verdict.anchor, &current);
            // Fail closed when the dictated session (and with
            // it the sealed package) is missing: unblocked
            // cannot be proven without the package.
            let blocked = match sessions
                .iter()
                .find(|session| session.id == verdict.session_id)
            {
                Some(session) => package_has_open_blockers(&session.package),
                None => true,
            };
            ReviewVerdictView {
                id: verdict.id.clone(),
                session_id: verdict.session_id.clone(),
                anchor: verdict.anchor.clone(),
                actor: verdict.actor.clone(),
                verdict: verdict.verdict,
                reason: verdict.reason.clone(),
                recorded_at_unix: verdict.recorded_at_unix,
                authorizes_close: verdict.verdict == ReviewVerdict::Approve
                    && assessment.state == FreshnessState::Current
                    && !blocked,
                freshness: assessment.state,
                stale_reasons: assessment.reasons,
            }
        })
        .collect();
    ReviewShow {
        schema_version: REVIEW_SCHEMA_VERSION,
        task_id,
        current_anchor: current,
        sessions: session_views,
        verdicts: verdict_views,
        latest_package_fingerprint: sessions
            .last()
            .map(|session| session.package.fingerprint.clone()),
    }
}

fn markdown_inline(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Renders the portable Markdown export of one package:
/// deterministic sections over the sealed snapshot, with the
/// fingerprint stated for offline verification. Text fields
/// are flattened to one line; the JSON export stays verbatim.
#[must_use]
pub fn render_package_markdown(package: &ReviewPackage) -> String {
    let mut out = String::new();
    out.push_str(&format!("# Review package {}\n\n", package.task_id));
    out.push_str(&format!(
        "- Fingerprint (SHA-256): `{}`\n",
        package.fingerprint
    ));
    out.push_str(&format!("- Opened by: {}\n", package.opened_by));
    out.push_str(&format!("- Opened at (unix): {}\n", package.opened_at_unix));
    out.push_str(&format!(
        "- Task revision: `{}`\n",
        package.anchor.task_revision
    ));
    match &package.anchor.code_revision {
        Some(code) => out.push_str(&format!("- Code revision: `{code}`\n")),
        None => out.push_str("- Code revision: unknown\n"),
    }
    match &package.anchor.incarnation {
        Some(incarnation) => {
            out.push_str(&format!("- Incarnation: `{incarnation}`\n"));
        }
        None => out.push_str("- Incarnation: unknown\n"),
    }
    out.push_str(&format!(
        "- Criteria digest: `{}`\n\n",
        package.anchor.criteria_digest()
    ));
    out.push_str("## Criteria\n\n");
    if package.criteria.is_empty() {
        out.push_str("- none\n");
    }
    for criterion in &package.criteria {
        out.push_str(&format!(
            "- #{} [{}] {} `{}`\n",
            criterion.index,
            if criterion.checked { "x" } else { " " },
            markdown_inline(&criterion.text),
            criterion.hash
        ));
        out.push_str(&format!(
            "  fulfilled_by_verified_support: {}\n",
            criterion.fulfilled_by_verified_support
        ));
        for record_id in &criterion.support_record_ids {
            out.push_str(&format!("  support: `{record_id}`\n"));
        }
        for gap in &criterion.gaps {
            out.push_str(&format!(
                "  gap {}: {}\n",
                gap.code,
                markdown_inline(&gap.explanation)
            ));
        }
    }
    out.push_str("\n## Evidence\n\n");
    if package.evidence.is_empty() {
        out.push_str("- none recorded\n");
    }
    for evidence in &package.evidence {
        out.push_str(&format!(
            "- `{}` criterion `{}` state {} freshness {}\n",
            evidence.record_id, evidence.criterion_hash, evidence.derived_state, evidence.freshness
        ));
    }
    out.push_str("\n## Execution receipts\n\n");
    if package.receipts.is_empty() {
        out.push_str("- none observed\n");
    }
    for receipt in &package.receipts {
        out.push_str(&format!(
            "- request `{}` receipt `{}` verdict {} result {} task_revision `{}` issued {}\n",
            receipt.request_id,
            receipt.receipt_id,
            receipt.verdict,
            receipt.result.as_deref().unwrap_or("unknown"),
            receipt.task_revision,
            receipt.issued_at_unix
        ));
    }
    out.push_str("\n## Open questions\n\n");
    if package.open_questions.is_empty() {
        out.push_str("- none open\n");
    }
    for question in &package.open_questions {
        out.push_str(&format!(
            "- #{} created {}\n",
            question.index,
            markdown_inline(&question.created_date)
        ));
    }
    out.push_str("\n## Conflicts\n\n");
    if package.conflicts.is_empty() {
        out.push_str("- none declared\n");
    }
    for conflict in &package.conflicts {
        out.push_str(&format!(
            "- {} [{}] {} — {} (next: {})\n",
            conflict.id,
            conflict.cause_code,
            markdown_inline(&conflict.cause),
            conflict.kind,
            markdown_inline(&conflict.next_action)
        ));
    }
    out.push_str("\n## Declared limits\n\n");
    if package.limits.is_empty() {
        out.push_str("- none declared\n");
    }
    for limit in &package.limits {
        match &limit.detail {
            Some(detail) => out.push_str(&format!(
                "- {}: {} ({})\n",
                limit.dimension,
                limit.status,
                markdown_inline(detail)
            )),
            None => out.push_str(&format!("- {}: {}\n", limit.dimension, limit.status)),
        }
    }
    out.push_str("\n## Change at anchoring\n\n");
    out.push_str(&format!("- Task status: {}\n", package.change.task_status));
    out.push_str(&format!(
        "- Criteria checked: {}/{}\n",
        package.change.criteria_checked, package.change.criteria_total
    ));
    match package.change.worktree_dirty {
        Some(dirty) => out.push_str(&format!("- Worktree dirty: {dirty}\n")),
        None => out.push_str("- Worktree dirty: unknown\n"),
    }
    if package.change.changed_files.is_empty() {
        out.push_str("- Changed files: none observed\n");
    } else {
        out.push_str("- Changed files:\n");
        for path in &package.change.changed_files {
            out.push_str(&format!("  - {}\n", markdown_inline(path)));
        }
        if package.change.changed_files_truncated {
            out.push_str("  - (truncated at the collector cap)\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(seed: &str) -> String {
        sha256_hex(seed.as_bytes())
    }

    fn criterion(index: u32, text: &str) -> CriterionAnchor {
        CriterionAnchor {
            index,
            hash: crate::criterion_identity(text),
        }
    }

    fn anchor() -> ReviewAnchor {
        ReviewAnchor {
            task_id: "TASK-1".to_string(),
            account: "local".to_string(),
            source_id: "manual".to_string(),
            incarnation: Some("inc-1".to_string()),
            task_revision: hash("task-bytes-v1"),
            code_revision: Some("a".repeat(40)),
            criteria: vec![criterion(1, "First criterion holds")],
        }
    }

    fn package_input(anchor: ReviewAnchor) -> ReviewPackageInput {
        ReviewPackageInput {
            anchor,
            opened_by: "alice".to_string(),
            opened_at_unix: 100,
            criteria: vec![PackageCriterion {
                index: 1,
                hash: crate::criterion_identity("First criterion holds"),
                text: "First criterion holds".to_string(),
                checked: true,
                fulfilled_by_verified_support: true,
                support_record_ids: vec!["ev-1".to_string()],
                gaps: Vec::new(),
            }],
            evidence: vec![PackageEvidence {
                record_id: "ev-1".to_string(),
                criterion_hash: crate::criterion_identity("First criterion holds"),
                derived_state: "verified".to_string(),
                freshness: "current".to_string(),
            }],
            receipts: Vec::new(),
            open_questions: Vec::new(),
            conflicts: Vec::new(),
            limits: Vec::new(),
            change: PackageChange {
                task_status: "To Do".to_string(),
                task_revision: hash("task-bytes-v1"),
                code_revision: Some("a".repeat(40)),
                worktree_dirty: Some(false),
                changed_files: Vec::new(),
                changed_files_truncated: false,
                criteria_checked: 1,
                criteria_total: 1,
            },
        }
    }

    fn session(id: &str, anchor: ReviewAnchor, at: i64) -> ReviewSessionRecord {
        let package = build_package(package_input(anchor.clone()));
        ReviewSessionRecord {
            id: id.to_string(),
            task_id: anchor.task_id.clone(),
            anchor,
            opened_by: "alice".to_string(),
            opened_at_unix: at,
            package,
        }
    }

    fn verdict_record(
        id: &str,
        session_id: &str,
        anchor: ReviewAnchor,
        verdict: ReviewVerdict,
    ) -> ReviewVerdictRecord {
        ReviewVerdictRecord {
            id: id.to_string(),
            session_id: session_id.to_string(),
            task_id: anchor.task_id.clone(),
            anchor,
            actor: "bob".to_string(),
            verdict,
            reason: "looks right".to_string(),
            recorded_at_unix: 110,
        }
    }

    #[test]
    fn freshness_is_current_only_when_every_dimension_matches() {
        let base = anchor();
        assert_eq!(
            assess_freshness(&base, &base).state,
            FreshnessState::Current
        );
        let mut moved = base.clone();
        moved.task_revision = hash("task-bytes-v2");
        let assessment = assess_freshness(&base, &moved);
        assert_eq!(assessment.state, FreshnessState::Stale);
        assert_eq!(assessment.reasons, vec!["task_revision_changed"]);
        let mut recoded = base.clone();
        recoded.code_revision = Some("b".repeat(40));
        assert_eq!(
            assess_freshness(&base, &recoded).reasons,
            vec!["code_revision_changed"]
        );
        let mut unlinked = base.clone();
        unlinked.code_revision = None;
        let assessment = assess_freshness(&base, &unlinked);
        assert_eq!(assessment.state, FreshnessState::Unknown);
        assert_eq!(assessment.reasons, vec!["code_revision_uncomparable"]);
    }

    #[test]
    fn criterion_edit_invalidates_reuse_even_without_code_revision() {
        let mut base = anchor();
        base.code_revision = None;
        let mut edited = base.clone();
        edited.code_revision = None;
        edited.criteria = vec![criterion(1, "First criterion changed")];
        let assessment = assess_freshness(&base, &edited);
        assert_eq!(assessment.state, FreshnessState::Stale);
        assert!(assessment.reasons.contains(&"criteria_changed".to_string()));
        let mut incarnation = base.clone();
        incarnation.incarnation = Some("inc-2".to_string());
        assert_eq!(
            assess_freshness(&base, &incarnation).reasons,
            vec!["incarnation_changed"]
        );
    }

    #[test]
    fn verdict_parse_accepts_only_named_spellings() {
        assert_eq!(
            ReviewVerdict::parse("approve").expect("approve"),
            ReviewVerdict::Approve
        );
        assert_eq!(
            ReviewVerdict::parse("request-changes").expect("request"),
            ReviewVerdict::RequestChanges
        );
        assert_eq!(
            ReviewVerdict::parse("maybe"),
            Err(ReviewError::InvalidVerdict)
        );
        assert_eq!(ReviewVerdict::Approve.as_str(), "approve");
        assert_eq!(ReviewVerdict::RequestChanges.as_str(), "request-changes");
    }

    #[test]
    fn package_fingerprint_seals_and_detects_tampering() {
        let mut package = build_package(package_input(anchor()));
        assert!(verify_package(&package));
        package.criteria[0].text = "Tampered criterion".to_string();
        assert!(!verify_package(&package));
        let markdown = render_package_markdown(&build_package(package_input(anchor())));
        assert!(markdown.contains("# Review package TASK-1"), "{markdown}");
        assert!(markdown.contains("## Declared limits"), "{markdown}");
    }

    fn canonical_string(value: &serde_json::Value) -> String {
        match value {
            serde_json::Value::Object(map) => {
                let mut entries: Vec<(&String, &serde_json::Value)> = map.iter().collect();
                entries.sort_by(|left, right| left.0.cmp(right.0));
                let parts: Vec<String> = entries
                    .iter()
                    .map(|(key, entry)| {
                        format!(
                            "{}:{}",
                            serde_json::to_string(key).expect("key"),
                            canonical_string(entry)
                        )
                    })
                    .collect();
                format!("{{{}}}", parts.join(","))
            }
            serde_json::Value::Array(items) => format!(
                "[{}]",
                items
                    .iter()
                    .map(canonical_string)
                    .collect::<Vec<String>>()
                    .join(",")
            ),
            other => other.to_string(),
        }
    }

    #[test]
    fn package_fingerprint_is_canonical_under_key_reordering() {
        let package = build_package(package_input(anchor()));
        let mut cleared = package.clone();
        cleared.fingerprint = String::new();
        let document = serde_json::to_value(&cleared).expect("document");
        // Independently built key-sorted serialization: this is
        // what an external verifier (sorted keys) recomputes,
        // in a build with or without preserve_order.
        assert_eq!(
            package.fingerprint,
            sha256_hex(canonical_string(&document).as_bytes())
        );
        let exported = serde_json::to_string(&package).expect("export");
        let reparsed: ReviewPackage =
            serde_json::from_str(&exported).expect("reparse exported package");
        assert!(verify_package(&reparsed));
    }

    #[test]
    fn open_blocks_duplicates_at_current_anchor_but_allows_after_verdict() {
        let current = anchor();
        let sessions = vec![session("rev-1", current.clone(), 100)];
        assert_eq!(
            check_open_allowed(&sessions, &[], &current),
            Err(ReviewError::DuplicateOpen)
        );
        let verdicts = vec![verdict_record(
            "verdict-1",
            "rev-1",
            current.clone(),
            ReviewVerdict::Approve,
        )];
        assert_eq!(check_open_allowed(&sessions, &verdicts, &current), Ok(()));
        assert_eq!(
            check_verdict_allowed(&sessions, &verdicts, &current),
            Err(ReviewError::DuplicateVerdict)
        );
    }

    #[test]
    fn verdict_requires_open_current_session() {
        let current = anchor();
        assert_eq!(
            check_verdict_allowed(&[], &[], &current),
            Err(ReviewError::NoOpenReview)
        );
        let sessions = vec![session("rev-1", current.clone(), 100)];
        assert_eq!(
            check_verdict_allowed(&sessions, &[], &current),
            Ok("rev-1".to_string())
        );
        let mut moved = current.clone();
        moved.task_revision = hash("task-bytes-v2");
        assert_eq!(
            check_verdict_allowed(&sessions, &[], &moved),
            Err(ReviewError::StaleAnchor)
        );
    }

    #[test]
    fn show_derives_stale_verdict_that_authorizes_nothing() {
        let anchored = anchor();
        let sessions = vec![session("rev-1", anchored.clone(), 100)];
        let verdicts = vec![verdict_record(
            "verdict-1",
            "rev-1",
            anchored,
            ReviewVerdict::Approve,
        )];
        let current = build_show(anchor(), &sessions, &verdicts);
        assert!(current.verdicts[0].authorizes_close);
        assert_eq!(current.sessions[0].state, ReviewSessionState::Decided);
        let mut moved = anchor();
        moved.task_revision = hash("task-bytes-v2");
        let stale = build_show(moved, &sessions, &verdicts);
        assert_eq!(stale.verdicts[0].freshness, FreshnessState::Stale);
        assert!(!stale.verdicts[0].authorizes_close);
        assert_eq!(
            stale.verdicts[0].stale_reasons,
            vec!["task_revision_changed"]
        );
    }

    #[test]
    fn fresh_approval_over_blocked_package_authorizes_nothing() {
        // Goldfish probe shape: one open question, three open
        // conflicts, no verified evidence and an unchecked,
        // unfulfilled criterion still approved fresh.
        let anchored = anchor();
        let mut input = package_input(anchored.clone());
        input.criteria[0].checked = false;
        input.criteria[0].fulfilled_by_verified_support = false;
        input.criteria[0].support_record_ids = Vec::new();
        input.criteria[0].gaps = vec![PackageGap {
            code: "missing".to_string(),
            explanation: "nothing recorded".to_string(),
        }];
        input.evidence = Vec::new();
        input.open_questions = vec![PackageQuestion {
            index: 1,
            created_date: "2026-01-01".to_string(),
        }];
        let conflict = |id: &str, kind: &str, cause_code: &str| PackageConflict {
            id: id.to_string(),
            kind: kind.to_string(),
            cause_code: cause_code.to_string(),
            cause: "cause".to_string(),
            next_action: "next".to_string(),
            criterion_hash: None,
            revision: None,
        };
        input.conflicts = vec![
            conflict("int-1", "evidence-pending", "evidence-pending"),
            conflict("int-2", "evidence-pending", "evidence-pending"),
            conflict("int-3", "question-open", "question-open"),
        ];
        let package = build_package(input);
        let sessions = vec![ReviewSessionRecord {
            id: "rev-1".to_string(),
            task_id: anchored.task_id.clone(),
            anchor: anchored.clone(),
            opened_by: "alice".to_string(),
            opened_at_unix: 100,
            package,
        }];
        let verdicts = vec![verdict_record(
            "verdict-1",
            "rev-1",
            anchored.clone(),
            ReviewVerdict::Approve,
        )];
        let shown = build_show(anchored, &sessions, &verdicts);
        assert_eq!(shown.verdicts[0].freshness, FreshnessState::Current);
        assert!(!shown.verdicts[0].authorizes_close);
    }

    #[test]
    fn historical_evidence_stale_conflict_alone_does_not_block() {
        let anchored = anchor();
        let mut input = package_input(anchored.clone());
        input.conflicts = vec![PackageConflict {
            id: "int-1".to_string(),
            kind: crate::INTERVENTION_EVIDENCE_STALE.to_string(),
            cause_code: "criterion-stale".to_string(),
            cause: "historical evidence".to_string(),
            next_action: "history stays attached to its own hash".to_string(),
            criterion_hash: Some(crate::criterion_identity("Superseded text")),
            revision: None,
        }];
        let sessions = vec![ReviewSessionRecord {
            id: "rev-1".to_string(),
            task_id: anchored.task_id.clone(),
            anchor: anchored.clone(),
            opened_by: "alice".to_string(),
            opened_at_unix: 100,
            package: build_package(input),
        }];
        let verdicts = vec![verdict_record(
            "verdict-1",
            "rev-1",
            anchored.clone(),
            ReviewVerdict::Approve,
        )];
        let shown = build_show(anchored, &sessions, &verdicts);
        assert_eq!(shown.verdicts[0].freshness, FreshnessState::Current);
        assert!(shown.verdicts[0].authorizes_close);
    }
}
