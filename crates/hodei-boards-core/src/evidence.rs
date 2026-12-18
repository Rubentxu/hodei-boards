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

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::claims::VerifiedPrincipal;

/// Version of the evidence record and export document shapes.
pub const EVIDENCE_SCHEMA_VERSION: u32 = 1;

/// Computes the lowercase hexadecimal SHA-256 digest of raw bytes.
///
/// This is the single hashing implementation shared by the backlog
/// adapter (task revisions, lock names) and this module (criterion
/// identities); `locks` re-exports it.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = bytes.to_vec();
    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in message.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (index, word) in chunk.chunks_exact(4).enumerate() {
            w[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
    let mut out = String::with_capacity(64);
    for word in state {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

/// Normalizes observed criterion text for identity purposes: trims
/// the ends and collapses internal whitespace runs to one space.
/// Presentation numbering and checkbox state are never part of the
/// text the backlog parser hands over, so they cannot leak in.
#[must_use]
pub fn normalize_criterion_text(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Stable identity of a criterion: SHA-256 of its normalized observed
/// text. Renumbering (`#2` becoming `#3`) keeps this identity;
/// modifying the text, even by one character, changes it.
#[must_use]
pub fn criterion_identity(text: &str) -> String {
    sha256_hex(normalize_criterion_text(text).as_bytes())
}

/// Whether `value` looks like a SHA-256 hex digest produced here.
#[must_use]
pub fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

/// Epistemic class of a record: how its content is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KnowledgeClass {
    /// Someone asserts it; not independently checked (publication).
    Declared,
    /// Actually executed or measured in this profile (observation).
    Observed,
    /// Computed from other records by a stated method.
    Derived,
    /// A suggestion; never presented as a fact.
    Proposed,
}

impl KnowledgeClass {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Declared => "declared",
            Self::Observed => "observed",
            Self::Derived => "derived",
            Self::Proposed => "proposed",
        }
    }

    /// Parses a wire name; unknown names are rejected.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "declared" => Some(Self::Declared),
            "observed" => Some(Self::Observed),
            "derived" => Some(Self::Derived),
            "proposed" => Some(Self::Proposed),
            _ => None,
        }
    }
}

/// Role of an evidence record. The four roles never substitute for
/// each other (AC6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecordKind {
    /// Affirmation: someone states the criterion holds.
    Claim,
    /// Support: evidence backing (or refuting) a criterion.
    Support,
    /// Evaluation: a relevance judgement over support records.
    Evaluation,
    /// Acceptance: a decision by an identified acceptor.
    Acceptance,
}

impl RecordKind {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Claim => "claim",
            Self::Support => "support",
            Self::Evaluation => "evaluation",
            Self::Acceptance => "acceptance",
        }
    }

    /// Parses a wire name; unknown names are rejected.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "claim" => Some(Self::Claim),
            "support" => Some(Self::Support),
            "evaluation" => Some(Self::Evaluation),
            "acceptance" => Some(Self::Acceptance),
            _ => None,
        }
    }
}

/// Outcome of an executed support.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExecutionResult {
    /// The execution passed.
    Pass,
    /// The execution ran and failed.
    Fail,
    /// Nothing was executed.
    NotRun,
    /// Execution was attempted or requested but blocked.
    Blocked,
}

impl ExecutionResult {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::NotRun => "not-run",
            Self::Blocked => "blocked",
        }
    }

    /// Parses a wire name; unknown names are rejected.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pass" => Some(Self::Pass),
            "fail" => Some(Self::Fail),
            "not-run" => Some(Self::NotRun),
            "blocked" => Some(Self::Blocked),
            _ => None,
        }
    }

    /// Whether this result can ever fulfill a criterion when the
    /// support is otherwise verified. Only `pass` can.
    #[must_use]
    pub const fn may_fulfill(self) -> bool {
        matches!(self, Self::Pass)
    }
}

/// Relevance verdict of an evaluation record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EvaluationVerdict {
    /// The evaluated support is pertinent to the criterion scope.
    Relevant,
    /// The evaluated support is not pertinent to the criterion scope.
    NotRelevant,
    /// Pertinence could not be determined.
    Indeterminate,
}

impl EvaluationVerdict {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Relevant => "relevant",
            Self::NotRelevant => "not-relevant",
            Self::Indeterminate => "indeterminate",
        }
    }

    /// Parses a wire name; unknown names are rejected.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "relevant" => Some(Self::Relevant),
            "not-relevant" => Some(Self::NotRelevant),
            "indeterminate" => Some(Self::Indeterminate),
            _ => None,
        }
    }
}

/// Where a record was produced. Imported records keep their declared
/// result but can never become `verified` in the destination from the
/// import alone (AC5): verification requires a local execution or
/// re-evaluation, recorded as such.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RecordOrigin {
    /// Produced and recorded in this profile.
    Local,
    /// Carried in by an import from the named source, when known.
    Imported {
        /// Origin source identifier, when the export declared one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_source: Option<String>,
    },
}

impl RecordOrigin {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Imported { .. } => "imported",
        }
    }

    /// Whether the record was produced in this profile.
    #[must_use]
    pub const fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }
}

/// Failure of evidence record validation or derivation inputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceError {
    /// A field failed hygiene or a kind-specific requirement; the
    /// payload is the dotted field path.
    InvalidField(&'static str),
    /// The record/export schema version is not interpreted here.
    UnsupportedVersion(u32),
    /// Referenced support record ids are not present in the store.
    UnknownReferences(Vec<String>),
    /// Duplicate criterion identity in one current-text snapshot
    /// (the same text twice renumbered is one identity presented
    /// twice; callers keep both presentations but one identity).
    DuplicateCriterion(String),
}

impl fmt::Display for EvidenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidField(field) => write!(f, "invalid evidence field {field}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported evidence version {version}")
            }
            Self::UnknownReferences(ids) => {
                write!(f, "unknown evidence references: {}", ids.join(", "))
            }
            Self::DuplicateCriterion(hash) => {
                write!(f, "duplicate criterion identity {hash}")
            }
        }
    }
}

impl std::error::Error for EvidenceError {}

const MAX_TEXT_FIELD_LEN: usize = 2048;
const MAX_LOCATOR_LEN: usize = 4096;

fn is_clean_token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && !value.chars().any(char::is_control)
        && value.trim() == value
}

fn is_optional_clean(value: &Option<String>, max: usize) -> bool {
    value
        .as_deref()
        .is_none_or(|text| is_clean_token(text, max))
}

/// One evidence record: claim, support, evaluation or acceptance.
///
/// `criterion_index` is presentation copied at recording time and is
/// never identity; `criterion_hash` (from [`criterion_identity`]) and
/// the `criterion_text` snapshot are the durable binding. History is
/// preserved verbatim when the criterion text later changes: the
/// record stays attached to its hash and simply stops applying.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceRecord {
    /// Record format version; only `EVIDENCE_SCHEMA_VERSION` is read.
    pub version: u32,
    /// Store-unique record identifier (opaque, producer-minted).
    pub id: String,
    /// Role of this record.
    pub kind: RecordKind,
    /// Visible task identifier the record applies to.
    pub task_id: String,
    /// Source identifier when the recording profile knows one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    /// Observed task-file revision (SHA-256 of file bytes) at
    /// recording time; provenance, not current applicability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_revision: Option<String>,
    /// Stable identity of the criterion text observed.
    pub criterion_hash: String,
    /// Criterion text snapshot at recording time.
    pub criterion_text: String,
    /// Presentation number at recording time; never identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criterion_index: Option<u32>,
    /// Code revision the execution ran against, when declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_revision: Option<String>,
    /// Who or what produced this record (never an assignee/session
    /// substituting a principal; see acceptance `acceptor`).
    pub producer: String,
    /// How it was produced: command line, review, import, and so on.
    pub method: String,
    /// How the content is known.
    pub knowledge_class: KnowledgeClass,
    /// Execution outcome; required for support records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<ExecutionResult>,
    /// Relevance verdict; required for evaluation records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<EvaluationVerdict>,
    /// Command actually executed for run-backed supports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Process exit code of the executed command, when run here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Artifact locators (paths or URLs). References only: this
    /// product never duplicates an artifact store (scope limit).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
    /// Record ids this record references (claim/evaluation/
    /// acceptance over support records, for example).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub references: Vec<String>,
    /// Acceptance scope statement; acceptance records only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Policy applied for the acceptance; acceptance records only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
    /// Native status the acceptance targets, when it claims one
    /// (for example `Done`); confirmation rules use it (AC7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_status: Option<String>,
    /// Who accepted, as a verified-shaped principal. In the local
    /// profile this is the explicitly declared local actor; an
    /// assignee, session or claim reference never substitutes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptor: Option<VerifiedPrincipal>,
    /// Canonical mutation receipt, when the acceptance is backed by
    /// one. Its absence is never filled in by invention (AC7).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_receipt: Option<String>,
    /// Where the record was produced.
    pub origin: RecordOrigin,
    /// Recording instant, Unix seconds.
    pub recorded_at: i64,
    /// Free-form producer note, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl EvidenceRecord {
    /// Validates hygiene and kind-specific requirements.
    pub fn validate(&self) -> Result<(), EvidenceError> {
        if self.version != EVIDENCE_SCHEMA_VERSION {
            return Err(EvidenceError::UnsupportedVersion(self.version));
        }
        if !is_clean_token(&self.id, MAX_TEXT_FIELD_LEN) {
            return Err(EvidenceError::InvalidField("id"));
        }
        if !is_clean_token(&self.task_id, MAX_TEXT_FIELD_LEN) {
            return Err(EvidenceError::InvalidField("taskId"));
        }
        if !is_optional_clean(&self.source_id, MAX_TEXT_FIELD_LEN) {
            return Err(EvidenceError::InvalidField("sourceId"));
        }
        if !is_optional_clean(&self.task_revision, 256)
            || self
                .task_revision
                .as_deref()
                .is_some_and(|revision| !is_sha256_hex(revision))
        {
            return Err(EvidenceError::InvalidField("taskRevision"));
        }
        if !is_sha256_hex(&self.criterion_hash) {
            return Err(EvidenceError::InvalidField("criterionHash"));
        }
        if normalize_criterion_text(&self.criterion_text).is_empty()
            || self.criterion_text.len() > MAX_TEXT_FIELD_LEN
            || self.criterion_text.chars().any(char::is_control)
        {
            return Err(EvidenceError::InvalidField("criterionText"));
        }
        if criterion_identity(&self.criterion_text) != self.criterion_hash {
            return Err(EvidenceError::InvalidField("criterionHash"));
        }
        if !is_optional_clean(&self.code_revision, MAX_TEXT_FIELD_LEN) {
            return Err(EvidenceError::InvalidField("codeRevision"));
        }
        if !is_clean_token(&self.producer, MAX_TEXT_FIELD_LEN) {
            return Err(EvidenceError::InvalidField("producer"));
        }
        if !is_clean_token(&self.method, MAX_TEXT_FIELD_LEN) {
            return Err(EvidenceError::InvalidField("method"));
        }
        if !is_optional_clean(&self.command, MAX_LOCATOR_LEN) {
            return Err(EvidenceError::InvalidField("command"));
        }
        for artifact in &self.artifacts {
            if !is_clean_token(artifact, MAX_LOCATOR_LEN) {
                return Err(EvidenceError::InvalidField("artifacts"));
            }
        }
        for reference in &self.references {
            if !is_clean_token(reference, MAX_TEXT_FIELD_LEN) {
                return Err(EvidenceError::InvalidField("references"));
            }
        }
        if !is_optional_clean(&self.scope, MAX_TEXT_FIELD_LEN) {
            return Err(EvidenceError::InvalidField("scope"));
        }
        if !is_optional_clean(&self.policy, MAX_TEXT_FIELD_LEN) {
            return Err(EvidenceError::InvalidField("policy"));
        }
        if !is_optional_clean(&self.target_status, 128) {
            return Err(EvidenceError::InvalidField("targetStatus"));
        }
        if !is_optional_clean(&self.canonical_receipt, MAX_TEXT_FIELD_LEN) {
            return Err(EvidenceError::InvalidField("canonicalReceipt"));
        }
        if !is_optional_clean(&self.note, MAX_TEXT_FIELD_LEN) {
            return Err(EvidenceError::InvalidField("note"));
        }
        if let RecordOrigin::Imported { from_source } = &self.origin {
            if !is_optional_clean(from_source, MAX_TEXT_FIELD_LEN) {
                return Err(EvidenceError::InvalidField("origin.fromSource"));
            }
        }
        match self.kind {
            RecordKind::Support if self.result.is_none() => {
                return Err(EvidenceError::InvalidField("result"));
            }
            RecordKind::Evaluation if self.verdict.is_none() => {
                return Err(EvidenceError::InvalidField("verdict"));
            }
            RecordKind::Acceptance => {
                let Some(acceptor) = &self.acceptor else {
                    return Err(EvidenceError::InvalidField("acceptor"));
                };
                if acceptor.subject.is_empty()
                    || acceptor.subject.len() > MAX_TEXT_FIELD_LEN
                    || acceptor.subject.chars().any(char::is_control)
                    || !crate::claims::is_principal_kind(&acceptor.kind)
                {
                    return Err(EvidenceError::InvalidField("acceptor"));
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Whether the record was actually executed in this profile:
    /// observed knowledge, local origin, a command and its exit code.
    /// A declared PASS without execution can never claim this.
    #[must_use]
    pub fn was_executed_here(&self) -> bool {
        self.knowledge_class == KnowledgeClass::Observed
            && self.origin.is_local()
            && self.command.is_some()
            && self.exit_code.is_some()
    }
}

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

/// One support record with its derived presentation state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SupportView {
    /// The stored record, verbatim.
    pub record: EvidenceRecord,
    /// Derived state against the current text and artifacts.
    pub derived_state: SupportDerivedState,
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
pub fn build_report(
    task_id: &str,
    task_revision: Option<String>,
    task_status: &str,
    current: &[CurrentCriterion],
    records: &[EvidenceRecord],
    artifact_state: impl Fn(&str) -> ArtifactState,
) -> EvidenceReport {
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
                let state = derive_support_state(record, present, &artifact_state);
                if present && state.fulfills() {
                    group.fulfilled_by_verified_support = true;
                }
                group.supports.push(SupportView {
                    record: record.clone(),
                    derived_state: state,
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
mod tests {
    use super::*;

    fn support(
        hash: &str,
        text: &str,
        result: ExecutionResult,
        knowledge: KnowledgeClass,
        origin: RecordOrigin,
    ) -> EvidenceRecord {
        EvidenceRecord {
            version: EVIDENCE_SCHEMA_VERSION,
            id: format!("ev-{hash:0>8}"),
            kind: RecordKind::Support,
            task_id: "TASK-1".to_string(),
            source_id: None,
            task_revision: None,
            criterion_hash: hash.to_string(),
            criterion_text: text.to_string(),
            criterion_index: Some(2),
            code_revision: None,
            producer: "tests".to_string(),
            method: "unit".to_string(),
            knowledge_class: knowledge,
            result: Some(result),
            verdict: None,
            command: None,
            exit_code: None,
            artifacts: Vec::new(),
            references: Vec::new(),
            scope: None,
            policy: None,
            target_status: None,
            acceptor: None,
            canonical_receipt: None,
            origin,
            recorded_at: 1_700_000_000,
            note: None,
        }
    }

    fn executed(hash: &str, text: &str) -> EvidenceRecord {
        let mut record = support(
            hash,
            text,
            ExecutionResult::Pass,
            KnowledgeClass::Observed,
            RecordOrigin::Local,
        );
        record.command = Some("true".to_string());
        record.exit_code = Some(0);
        record
    }

    #[test]
    fn sha256_matches_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn criterion_identity_survives_renumbering_not_editing() {
        let text = "The widget renders within 100 ms";
        let hash = criterion_identity(text);
        // Same observed text under another presentation number.
        assert_eq!(
            criterion_identity("  The widget   renders within 100 ms "),
            hash
        );
        // One character edited: different identity.
        assert_ne!(criterion_identity("The widget renders within 101 ms"), hash);
        assert_ne!(
            criterion_identity("The widget renders within 100 mss"),
            hash
        );
    }

    #[test]
    fn executed_pass_is_verified_and_fulfills() {
        let text = "Criterion two text";
        let hash = criterion_identity(text);
        let record = executed(&hash, text);
        record.validate().expect("valid");
        let state = derive_support_state(&record, true, |_| ArtifactState::Unchecked);
        assert_eq!(state, SupportDerivedState::Verified);
        assert!(state.fulfills());
    }

    #[test]
    fn declared_pass_without_execution_never_verifies() {
        let text = "Criterion two text";
        let hash = criterion_identity(text);
        let mut record = support(
            &hash,
            text,
            ExecutionResult::Pass,
            KnowledgeClass::Declared,
            RecordOrigin::Local,
        );
        let state = derive_support_state(&record, true, |_| ArtifactState::Available);
        assert_eq!(state, SupportDerivedState::Declared);
        record.artifacts = vec!["out/report.txt".to_string()];
        let state = derive_support_state(&record, true, |_| ArtifactState::Available);
        assert_eq!(state, SupportDerivedState::Available);
        let state = derive_support_state(&record, true, |_| ArtifactState::Unavailable);
        assert_eq!(state, SupportDerivedState::NotAvailable);
        let state = derive_support_state(&record, true, |_| ArtifactState::Unchecked);
        assert_eq!(state, SupportDerivedState::Declared);
        // Imported observed run: still not verified by the import.
        let mut imported = executed(&hash, text);
        imported.origin = RecordOrigin::Imported {
            from_source: Some("src-a".to_string()),
        };
        imported.artifacts = vec!["out/report.txt".to_string()];
        let state = derive_support_state(&imported, true, |_| ArtifactState::Available);
        assert_eq!(state, SupportDerivedState::Available);
    }

    #[test]
    fn not_run_blocked_failed_and_stale_never_fulfill() {
        let text = "Criterion two text";
        let hash = criterion_identity(text);
        for (result, expected) in [
            (ExecutionResult::NotRun, SupportDerivedState::NotRun),
            (ExecutionResult::Blocked, SupportDerivedState::Blocked),
            (ExecutionResult::Fail, SupportDerivedState::Failed),
        ] {
            let record = support(
                &hash,
                text,
                result,
                KnowledgeClass::Declared,
                RecordOrigin::Local,
            );
            let state = derive_support_state(&record, true, |_| ArtifactState::Available);
            assert_eq!(state, expected);
            assert!(!state.fulfills());
        }
        let record = executed(&hash, text);
        let state = derive_support_state(&record, false, |_| ArtifactState::Available);
        assert_eq!(state, SupportDerivedState::Stale);
        assert!(!state.fulfills());
    }

    #[test]
    fn report_keeps_history_after_edit_and_delete() {
        let old_text = "Original criterion";
        let old_hash = criterion_identity(old_text);
        let record = executed(&old_hash, old_text);
        // Text edited by one character: identity moved to history.
        let edited = vec![CurrentCriterion {
            index: 1,
            text: "Originall criterion".to_string(),
        }];
        let report = build_report(
            "TASK-1",
            None,
            "To Do",
            &edited,
            std::slice::from_ref(&record),
            |_| ArtifactState::Unchecked,
        );
        assert_eq!(report.criteria.len(), 1);
        assert!(!report.criteria[0].fulfilled_by_verified_support);
        assert_eq!(report.historical.len(), 1);
        assert_eq!(
            report.historical[0].supports[0].derived_state,
            SupportDerivedState::Stale
        );
        // Renumbered only: same identity, still fulfilled, index moved.
        let renumbered = vec![
            CurrentCriterion {
                index: 1,
                text: "Inserted first".to_string(),
            },
            CurrentCriterion {
                index: 2,
                text: old_text.to_string(),
            },
        ];
        let report = build_report(
            "TASK-1",
            None,
            "To Do",
            &renumbered,
            std::slice::from_ref(&record),
            |_| ArtifactState::Unchecked,
        );
        assert!(report.historical.is_empty());
        let group = &report.criteria[1];
        assert_eq!(group.current_index, Some(2));
        assert!(group.fulfilled_by_verified_support);
        // Deleted: history only.
        let report = build_report(
            "TASK-1",
            None,
            "To Do",
            &[],
            std::slice::from_ref(&record),
            |_| ArtifactState::Unchecked,
        );
        assert!(report.criteria.is_empty());
        assert_eq!(report.historical.len(), 1);
    }

    #[test]
    fn acceptance_confirmation_requires_receipt_for_confirmed() {
        let text = "Criterion text";
        let hash = criterion_identity(text);
        let mut record = support(
            &hash,
            text,
            ExecutionResult::Pass,
            KnowledgeClass::Declared,
            RecordOrigin::Local,
        );
        record.kind = RecordKind::Acceptance;
        record.result = None;
        record.acceptor = Some(VerifiedPrincipal {
            subject: "alice".to_string(),
            kind: "local".to_string(),
            account: None,
        });
        record.validate().expect("valid acceptance");
        assert_eq!(
            acceptance_confirmation(&record, true, "To Do"),
            AcceptanceConfirmation::RecordedPending
        );
        record.target_status = Some("Done".to_string());
        assert_eq!(
            acceptance_confirmation(&record, true, "Done"),
            AcceptanceConfirmation::ObservedExternal
        );
        record.canonical_receipt = Some("rcpt-1".to_string());
        assert_eq!(
            acceptance_confirmation(&record, true, "Done"),
            AcceptanceConfirmation::ConfirmedByReceipt
        );
        assert_eq!(
            acceptance_confirmation(&record, false, "Done"),
            AcceptanceConfirmation::Historical
        );
    }

    #[test]
    fn validation_rejects_hash_text_mismatch_and_bad_kinds() {
        let text = "Criterion text";
        let mut record = executed(&"0".repeat(64), text);
        assert_eq!(
            record.validate(),
            Err(EvidenceError::InvalidField("criterionHash"))
        );
        record.criterion_hash = criterion_identity(text);
        record.kind = RecordKind::Evaluation;
        record.verdict = None;
        assert_eq!(
            record.validate(),
            Err(EvidenceError::InvalidField("verdict"))
        );
        record.kind = RecordKind::Acceptance;
        record.acceptor = None;
        assert_eq!(
            record.validate(),
            Err(EvidenceError::InvalidField("acceptor"))
        );
    }
}
