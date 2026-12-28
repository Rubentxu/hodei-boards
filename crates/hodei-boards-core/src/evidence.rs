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

/// Descriptive freshness of one support record's recorded
/// provenance against the revisions observed now (HDB-53).
///
/// This is exposure, not derivation: it never changes the derived
/// state by itself. `unknown` means some compared revision is not
/// known (the record declared no provenance for that dimension, or
/// no current revision was supplied), so no currency is claimed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SupportFreshness {
    /// Both compared dimensions are known and match the current
    /// task and code revisions.
    Current,
    /// At least one compared dimension cannot be compared.
    #[default]
    Unknown,
    /// The recorded task revision differs from the current one:
    /// the task file changed since recording (body edit,
    /// renumbering or any other byte change), while the criterion
    /// identity itself may still be present (HDB-31).
    StaleTaskRevision,
    /// The recorded code revision differs from the current one.
    StaleCodeRevision,
    /// Both dimensions differ from the current revisions.
    StaleRevision,
}

impl SupportFreshness {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Unknown => "unknown",
            Self::StaleTaskRevision => "stale-task-revision",
            Self::StaleCodeRevision => "stale-code-revision",
            Self::StaleRevision => "stale-revision",
        }
    }

    /// Whether freshness is affirmatively current (both dimensions
    /// known and matching). `unknown` is never current.
    #[must_use]
    pub const fn is_current(self) -> bool {
        matches!(self, Self::Current)
    }
}

fn dimension_stale(recorded: &Option<String>, current: Option<&str>) -> Option<bool> {
    match (recorded.as_deref(), current) {
        (Some(recorded), Some(current)) => Some(recorded != current),
        _ => None,
    }
}

/// Compares a record's recorded provenance with the revisions
/// observed now. Either current revision may be `None` (not
/// observed by this caller), which yields `unknown` for that
/// dimension rather than a presumed match.
#[must_use]
pub fn support_freshness(
    record: &EvidenceRecord,
    current_task_revision: Option<&str>,
    current_code_revision: Option<&str>,
) -> SupportFreshness {
    let task = dimension_stale(&record.task_revision, current_task_revision);
    let code = dimension_stale(&record.code_revision, current_code_revision);
    match (task, code) {
        (Some(true), Some(true)) => SupportFreshness::StaleRevision,
        (Some(true), _) => SupportFreshness::StaleTaskRevision,
        (_, Some(true)) => SupportFreshness::StaleCodeRevision,
        (Some(false), Some(false)) => SupportFreshness::Current,
        _ => SupportFreshness::Unknown,
    }
}

/// Optional freshness demanded by the caller of the derivation
/// (HDB-53). Each `Some` dimension demands that the support's
/// recorded provenance equal that current revision to accredit;
/// a `None` dimension is unconstrained. Demanding a dimension the
/// record never declared provenance for cannot be satisfied:
/// unknown provenance never accredits as current (fail closed).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FreshnessRequirement {
    /// Demanded current task-file revision, when body freshness
    /// is required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_revision: Option<String>,
    /// Demanded current code revision, when code freshness is
    /// required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_revision: Option<String>,
}

impl FreshnessRequirement {
    /// Demands nothing: every support satisfies it vacuously.
    /// Equivalent to passing no requirement at all.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            task_revision: None,
            code_revision: None,
        }
    }

    /// Whether any dimension is demanded.
    #[must_use]
    pub const fn requires_any(&self) -> bool {
        self.task_revision.is_some() || self.code_revision.is_some()
    }

    /// Whether `record` provenance satisfies every demanded
    /// dimension. A demanded dimension with absent recorded
    /// provenance is not satisfied.
    #[must_use]
    pub fn is_satisfied_by(&self, record: &EvidenceRecord) -> bool {
        let task_ok = self
            .task_revision
            .as_deref()
            .is_none_or(|demanded| record.task_revision.as_deref() == Some(demanded));
        let code_ok = self
            .code_revision
            .as_deref()
            .is_none_or(|demanded| record.code_revision.as_deref() == Some(demanded));
        task_ok && code_ok
    }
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

/// One captured commit rewrite: the commit Git replaced (`old`) and
/// the commit it stands for now (`new`) (HDB-82).
///
/// Pairs come from `post-rewrite` stdin lines
/// (`<old> <new>`, one per rewritten commit). A squash reports
/// several origins against the same destination; both sides of
/// every pair are conserved verbatim, never merged away.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RewritePair {
    /// Commit replaced by the rewrite.
    pub old_commit: String,
    /// Commit the old commit was rewritten to.
    pub new_commit: String,
}

/// Result of parsing `post-rewrite` stdin (HDB-82).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RewritePairsParse {
    /// Parsed origin/destination pairs, deduplicated, in line order.
    pub pairs: Vec<RewritePair>,
    /// Recoverable diagnostics for skipped malformed segments.
    pub diagnostics: Vec<String>,
}

/// Parses `post-rewrite` stdin into origin/destination pairs
/// (HDB-82).
///
/// Accepts the real hook stdin form (one `<old> <new>` line per
/// rewritten commit, with optional trailing fields Git may append)
/// and the flattened form the managed hook script writes into the
/// event log (lines joined with `;`). Malformed segments are
/// skipped with a diagnostic; nothing is invented for them.
#[must_use]
pub fn parse_post_rewrite_pairs(stdin: &str) -> RewritePairsParse {
    let mut parsed = RewritePairsParse::default();
    for segment in stdin.split(['\n', ';']) {
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        let fields: Vec<&str> = segment.split_whitespace().collect();
        if fields.len() < 2 {
            parsed.diagnostics.push(format!(
                "skipping malformed post-rewrite segment {segment:?}: expected at least 2 fields, found {}",
                fields.len()
            ));
            continue;
        }
        let pair = RewritePair {
            old_commit: fields[0].to_string(),
            new_commit: fields[1].to_string(),
        };
        if !parsed.pairs.contains(&pair) {
            parsed.pairs.push(pair);
        }
    }
    parsed
}

/// Resolves the terminal commit a captured rewrite chain leads to
/// (HDB-82).
///
/// Follows `old -> new` edges transitively (an amend may rewrite a
/// commit a later rebase rewrites again; a squash reports several
/// origins converging on one destination, plus the intermediate
/// amend pairs behind it). Returns `Some(terminal)` only when
/// every path from `commit` converges on exactly one terminal —
/// including `commit` itself when no captured pair touches it.
/// Returns `None` (unknown, fail closed) when the captured pairs
/// leave the resolution ambiguous (several terminals) or cyclic
/// (no terminal): no equivalence is invented for those.
#[must_use]
pub fn rewrite_terminal(commit: &str, pairs: &[RewritePair]) -> Option<String> {
    let mut edges: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for pair in pairs {
        edges
            .entry(pair.old_commit.as_str())
            .or_default()
            .insert(pair.new_commit.as_str());
    }
    let mut terminals: BTreeSet<String> = BTreeSet::new();
    let mut visited: BTreeSet<&str> = BTreeSet::new();
    let mut frontier: Vec<&str> = vec![commit];
    while let Some(node) = frontier.pop() {
        if !visited.insert(node) {
            continue;
        }
        let next: Vec<&str> = edges
            .get(node)
            .map(|targets| {
                targets
                    .iter()
                    .copied()
                    .filter(|target| *target != node)
                    .collect()
            })
            .unwrap_or_default();
        if next.is_empty() {
            terminals.insert(node.to_string());
        } else {
            frontier.extend(next);
        }
    }
    if terminals.len() == 1 {
        terminals.into_iter().next()
    } else {
        None
    }
}

/// Descriptive rewrite status of one support record's recorded
/// code revision against the captured rewrites (HDB-82).
///
/// Exposure only, like [`SupportFreshness`]: it never changes the
/// derived state by itself. `unknown` means the record declared no
/// code revision, or the captured pairs leave its resolution
/// ambiguous or cyclic, so no currency is claimed either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EvidenceRewriteStatus {
    /// The recorded code revision is known and no captured rewrite
    /// supersedes it (it may itself be a rewrite destination).
    Current,
    /// Some compared revision cannot be compared.
    #[default]
    Unknown,
    /// A captured rewrite chain superseded the recorded code
    /// revision: the exact commit the support ran against no
    /// longer stands. The record stays as history and needs a
    /// fresh validation against the rewritten revision.
    Superseded,
}

impl EvidenceRewriteStatus {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Unknown => "unknown",
            Self::Superseded => "superseded",
        }
    }

    /// Whether a captured rewrite superseded the recorded code
    /// revision.
    #[must_use]
    pub const fn is_superseded(self) -> bool {
        matches!(self, Self::Superseded)
    }
}

fn rewrite_assessment(
    record: &EvidenceRecord,
    rewrites: &[RewritePair],
) -> (EvidenceRewriteStatus, Option<String>) {
    if rewrites.is_empty() {
        // The caller supplied no captured rewrites: no currency is
        // claimed either way, and reports keep their previous shape.
        return (EvidenceRewriteStatus::Unknown, None);
    }
    let Some(code_revision) = &record.code_revision else {
        return (EvidenceRewriteStatus::Unknown, None);
    };
    match rewrite_terminal(code_revision, rewrites) {
        Some(terminal) if terminal == *code_revision => (EvidenceRewriteStatus::Current, None),
        Some(terminal) => (EvidenceRewriteStatus::Superseded, Some(terminal)),
        None => (EvidenceRewriteStatus::Unknown, None),
    }
}

/// Compares a record's recorded code revision with the captured
/// rewrites (HDB-82). With no captured pairs supplied — or no
/// declared code revision — the status is `unknown`; with pairs
/// supplied, `current` means no captured rewrite supersedes the
/// recorded revision.
#[must_use]
pub fn evidence_rewrite_status(
    record: &EvidenceRecord,
    rewrites: &[RewritePair],
) -> EvidenceRewriteStatus {
    rewrite_assessment(record, rewrites).0
}

/// Terminal commit a captured rewrite chain superseded the
/// record's code revision with, when superseded (HDB-82).
#[must_use]
pub fn superseded_by(record: &EvidenceRecord, rewrites: &[RewritePair]) -> Option<String> {
    rewrite_assessment(record, rewrites).1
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

    fn revision_hex(pair: &str) -> String {
        pair.repeat(32)
    }

    fn executed_with_provenance(
        hash: &str,
        text: &str,
        task_revision: Option<String>,
        code_revision: Option<String>,
    ) -> EvidenceRecord {
        let mut record = executed(hash, text);
        record.task_revision = task_revision;
        record.code_revision = code_revision;
        record
    }

    #[test]
    fn freshness_exposure_distinguishes_dimensions_without_degrading() {
        let text = "Freshness criterion holds";
        let hash = criterion_identity(text);
        let task_then = revision_hex("a1");
        let task_now = revision_hex("b2");
        let record = executed_with_provenance(
            &hash,
            text,
            Some(task_then.clone()),
            Some("code-a".to_string()),
        );
        record.validate().expect("valid provenance");
        // Both dimensions match: affirmatively current.
        assert_eq!(
            support_freshness(&record, Some(&task_then), Some("code-a")),
            SupportFreshness::Current
        );
        assert!(support_freshness(&record, Some(&task_then), Some("code-a")).is_current());
        // Body/task dimension moved only.
        assert_eq!(
            support_freshness(&record, Some(&task_now), Some("code-a")),
            SupportFreshness::StaleTaskRevision
        );
        // Code dimension moved only.
        assert_eq!(
            support_freshness(&record, Some(&task_then), Some("code-b")),
            SupportFreshness::StaleCodeRevision
        );
        // Both moved.
        assert_eq!(
            support_freshness(&record, Some(&task_now), Some("code-b")),
            SupportFreshness::StaleRevision
        );
        // Unobserved current code revision: unknown, never presumed.
        assert_eq!(
            support_freshness(&record, Some(&task_then), None),
            SupportFreshness::Unknown
        );
        // Record without declared provenance: unknown.
        let bare = executed(&hash, text);
        assert_eq!(
            support_freshness(&bare, Some(&task_then), Some("code-a")),
            SupportFreshness::Unknown
        );
    }

    #[test]
    fn required_freshness_degrades_only_accreditation() {
        let text = "Freshness criterion holds";
        let hash = criterion_identity(text);
        let task_then = revision_hex("a1");
        let task_now = revision_hex("b2");
        let record = executed_with_provenance(
            &hash,
            text,
            Some(task_then.clone()),
            Some("code-a".to_string()),
        );
        let unchecked = |_: &str| ArtifactState::Unchecked;
        // Before: default derivation accredits verbatim.
        assert_eq!(
            derive_support_state(&record, true, unchecked),
            SupportDerivedState::Verified
        );
        assert_eq!(
            derive_support_state_with_freshness(&record, true, unchecked, None),
            SupportDerivedState::Verified
        );
        assert_eq!(
            derive_support_state_with_freshness(
                &record,
                true,
                unchecked,
                Some(&FreshnessRequirement::none())
            ),
            SupportDerivedState::Verified
        );
        // Body changed under a demanded current task revision:
        // no longer accredits in current.
        let body_fresh = FreshnessRequirement {
            task_revision: Some(task_now.clone()),
            code_revision: None,
        };
        let degraded =
            derive_support_state_with_freshness(&record, true, unchecked, Some(&body_fresh));
        assert_eq!(degraded, SupportDerivedState::StaleRevision);
        assert!(!degraded.fulfills());
        // Code changed under a demanded current code revision.
        let code_fresh = FreshnessRequirement {
            task_revision: None,
            code_revision: Some("code-b".to_string()),
        };
        assert_eq!(
            derive_support_state_with_freshness(&record, true, unchecked, Some(&code_fresh)),
            SupportDerivedState::StaleRevision
        );
        // Demanded revisions equal to the recorded provenance:
        // still accredits.
        let satisfied = FreshnessRequirement {
            task_revision: Some(task_then.clone()),
            code_revision: Some("code-a".to_string()),
        };
        assert_eq!(
            derive_support_state_with_freshness(&record, true, unchecked, Some(&satisfied)),
            SupportDerivedState::Verified
        );
        // Demanding a dimension the record never declared fails
        // closed instead of presuming currency.
        let bare = executed(&hash, text);
        assert_eq!(
            derive_support_state_with_freshness(&bare, true, unchecked, Some(&code_fresh)),
            SupportDerivedState::StaleRevision
        );
        // Non-accrediting states keep their precise meaning.
        let text2 = "Declared criterion text";
        let hash2 = criterion_identity(text2);
        let mut declared = support(
            &hash2,
            text2,
            ExecutionResult::Pass,
            KnowledgeClass::Declared,
            RecordOrigin::Local,
        );
        declared.task_revision = Some(task_then.clone());
        assert_eq!(
            derive_support_state_with_freshness(&declared, true, unchecked, Some(&body_fresh)),
            SupportDerivedState::Declared
        );
        let failed = support(
            &hash2,
            text2,
            ExecutionResult::Fail,
            KnowledgeClass::Observed,
            RecordOrigin::Local,
        );
        assert_eq!(
            derive_support_state_with_freshness(&failed, true, unchecked, Some(&body_fresh)),
            SupportDerivedState::Failed
        );
    }

    #[test]
    fn report_freshness_before_after_and_renumber_reuse() {
        let text = "Freshness criterion holds";
        let hash = criterion_identity(text);
        let task_then = revision_hex("a1");
        let task_now = revision_hex("b2");
        let record = executed_with_provenance(
            &hash,
            text,
            Some(task_then.clone()),
            Some("code-a".to_string()),
        );
        let current = vec![CurrentCriterion {
            index: 1,
            text: text.to_string(),
        }];
        // Before: without demanding freshness the report accredits
        // exactly as before, but exposes the moved task dimension
        // and the observed current code revision.
        let exposed = build_report_with_freshness(
            "TASK-1",
            Some(task_now.clone()),
            "To Do",
            &current,
            std::slice::from_ref(&record),
            |_| ArtifactState::Unchecked,
            Some("code-b".to_string()),
            None,
        );
        assert_eq!(exposed.current_code_revision.as_deref(), Some("code-b"));
        assert!(exposed.required_freshness.is_none());
        let support = &exposed.criteria[0].supports[0];
        assert_eq!(support.derived_state, SupportDerivedState::Verified);
        assert_eq!(support.freshness, SupportFreshness::StaleRevision);
        assert!(exposed.criteria[0].fulfilled_by_verified_support);
        // After: demanding the current revisions stops accrediting
        // in current (body and code both moved here).
        let demanded = FreshnessRequirement {
            task_revision: Some(task_now.clone()),
            code_revision: Some("code-b".to_string()),
        };
        let degraded = build_report_with_freshness(
            "TASK-1",
            Some(task_now.clone()),
            "To Do",
            &current,
            std::slice::from_ref(&record),
            |_| ArtifactState::Unchecked,
            Some("code-b".to_string()),
            Some(&demanded),
        );
        assert_eq!(
            degraded.required_freshness.as_ref(),
            Some(&demanded),
            "the report states the freshness it was derived under"
        );
        let support = &degraded.criteria[0].supports[0];
        assert_eq!(support.derived_state, SupportDerivedState::StaleRevision);
        assert!(!degraded.criteria[0].fulfilled_by_verified_support);
        // Renumbering keeps the identity and the default reuse
        // (HDB-31); only the descriptive task freshness notes the
        // file bytes moved.
        let renumbered = vec![
            CurrentCriterion {
                index: 1,
                text: "Inserted first".to_string(),
            },
            CurrentCriterion {
                index: 2,
                text: text.to_string(),
            },
        ];
        let reused = build_report(
            "TASK-1",
            Some(task_now),
            "To Do",
            &renumbered,
            std::slice::from_ref(&record),
            |_| ArtifactState::Unchecked,
        );
        let group = &reused.criteria[1];
        assert_eq!(group.current_index, Some(2));
        assert!(group.fulfilled_by_verified_support);
        assert_eq!(
            group.supports[0].derived_state,
            SupportDerivedState::Verified
        );
        assert_eq!(
            group.supports[0].freshness,
            SupportFreshness::StaleTaskRevision
        );
        assert!(reused.current_code_revision.is_none());
        assert!(reused.required_freshness.is_none());
    }

    #[test]
    fn support_view_without_freshness_still_deserializes() {
        // Documents written before HDB-53 carry no freshness field.
        let text = "Freshness criterion holds";
        let hash = criterion_identity(text);
        let record = executed(&hash, text);
        let view = SupportView {
            record,
            derived_state: SupportDerivedState::Verified,
            freshness: SupportFreshness::Unknown,
            rewrite_status: EvidenceRewriteStatus::Unknown,
            superseded_by: None,
        };
        let wire = serde_json::to_value(&view).expect("serialize view");
        assert!(
            wire.get("freshness").is_none(),
            "unknown stays off the wire"
        );
        assert!(
            wire.get("rewriteStatus").is_none(),
            "unknown rewrite status stays off the wire"
        );
        assert!(wire.get("supersededBy").is_none(), "{wire}");
        let reparsed: SupportView =
            serde_json::from_value(wire).expect("view without freshness parses");
        assert_eq!(reparsed.freshness, SupportFreshness::Unknown);
        assert_eq!(reparsed.rewrite_status, EvidenceRewriteStatus::Unknown);
        assert_eq!(reparsed.superseded_by, None);
    }

    fn pair(old: &str, new: &str) -> RewritePair {
        RewritePair {
            old_commit: old.to_string(),
            new_commit: new.to_string(),
        }
    }

    #[test]
    fn post_rewrite_pairs_parse_real_flattened_and_malformed() {
        let real = parse_post_rewrite_pairs("old1 new1\nold2 new2 extra\n");
        assert_eq!(
            real.pairs,
            vec![pair("old1", "new1"), pair("old2", "new2")],
            "{real:?}"
        );
        assert!(real.diagnostics.is_empty(), "{real:?}");
        let flattened = parse_post_rewrite_pairs("old1 new1;old2 new2;");
        assert_eq!(flattened.pairs, real.pairs, "{flattened:?}");
        let malformed = parse_post_rewrite_pairs("lonely\nold1 new1\n");
        assert_eq!(malformed.pairs, vec![pair("old1", "new1")]);
        assert_eq!(malformed.diagnostics.len(), 1, "{malformed:?}");
        let duplicate = parse_post_rewrite_pairs("old1 new1\nold1 new1\n");
        assert_eq!(duplicate.pairs, vec![pair("old1", "new1")]);
    }

    #[test]
    fn rewrite_terminal_follows_chains_and_squash_without_inventing() {
        let chain = vec![pair("a", "b"), pair("b", "c")];
        assert_eq!(rewrite_terminal("a", &chain).as_deref(), Some("c"));
        assert_eq!(rewrite_terminal("b", &chain).as_deref(), Some("c"));
        assert_eq!(rewrite_terminal("c", &chain).as_deref(), Some("c"));
        assert_eq!(
            rewrite_terminal("untouched", &chain).as_deref(),
            Some("untouched")
        );
        // Squash: several origins converge on one destination, with
        // the intermediate amend pairs behind the same squash.
        let squash = vec![
            pair("s1", "mid"),
            pair("mid", "final"),
            pair("s1", "final"),
            pair("s2", "final"),
            pair("s3", "final"),
        ];
        for origin in ["s1", "mid", "s2", "s3"] {
            assert_eq!(
                rewrite_terminal(origin, &squash).as_deref(),
                Some("final"),
                "{origin}"
            );
        }
        // Cycle and ambiguity stay unknown: nothing is invented.
        let cycle = vec![pair("x", "y"), pair("y", "x")];
        assert_eq!(rewrite_terminal("x", &cycle), None);
        let ambiguous = vec![pair("a", "b"), pair("a", "c")];
        assert_eq!(rewrite_terminal("a", &ambiguous), None);
        // A self-pair is identity, never a loop.
        let identity = vec![pair("a", "a")];
        assert_eq!(rewrite_terminal("a", &identity).as_deref(), Some("a"));
    }

    #[test]
    fn superseded_support_needs_revalidation_others_unchanged() {
        let text = "Rewrite criterion holds";
        let hash = criterion_identity(text);
        let rewrites = vec![pair("code-old", "code-new")];
        let unchecked = |_: &str| ArtifactState::Unchecked;
        let mut record = executed_with_provenance(&hash, text, None, Some("code-old".to_string()));
        record.id = "ev-superseded".to_string();
        assert_eq!(
            evidence_rewrite_status(&record, &rewrites),
            EvidenceRewriteStatus::Superseded
        );
        assert_eq!(
            superseded_by(&record, &rewrites).as_deref(),
            Some("code-new")
        );
        // Without captured pairs the same record accredits as before.
        assert_eq!(
            derive_support_state_with_freshness_and_rewrites(&record, true, unchecked, None, &[],),
            SupportDerivedState::Verified
        );
        let degraded = derive_support_state_with_freshness_and_rewrites(
            &record, true, unchecked, None, &rewrites,
        );
        assert_eq!(degraded, SupportDerivedState::NeedsRevalidation);
        assert!(!degraded.fulfills());
        assert_eq!(degraded.as_str(), "needs-revalidation");
        // A fresh support against the rewritten revision accredits.
        let fresh = executed_with_provenance(&hash, text, None, Some("code-new".to_string()));
        assert_eq!(
            evidence_rewrite_status(&fresh, &rewrites),
            EvidenceRewriteStatus::Current
        );
        assert_eq!(superseded_by(&fresh, &rewrites), None);
        assert_eq!(
            derive_support_state_with_freshness_and_rewrites(
                &fresh, true, unchecked, None, &rewrites,
            ),
            SupportDerivedState::Verified
        );
        // No declared code revision: unknown, derivation unchanged.
        let bare = executed(&hash, text);
        assert_eq!(
            evidence_rewrite_status(&bare, &rewrites),
            EvidenceRewriteStatus::Unknown
        );
        assert_eq!(
            derive_support_state_with_freshness_and_rewrites(
                &bare, true, unchecked, None, &rewrites,
            ),
            SupportDerivedState::Verified
        );
        // A declared (never fulfilling) support keeps its precise
        // state; only the descriptive status signals supersession.
        let mut declared = support(
            &hash,
            text,
            ExecutionResult::Pass,
            KnowledgeClass::Declared,
            RecordOrigin::Local,
        );
        declared.code_revision = Some("code-old".to_string());
        assert_eq!(
            derive_support_state_with_freshness_and_rewrites(
                &declared, true, unchecked, None, &rewrites,
            ),
            SupportDerivedState::Declared
        );
        assert!(evidence_rewrite_status(&declared, &rewrites).is_superseded());
    }

    #[test]
    fn report_with_rewrites_preserves_record_and_stops_fulfilling() {
        let text = "Rewrite criterion holds";
        let hash = criterion_identity(text);
        let rewrites = vec![pair("code-old", "code-new"), pair("other", "code-new")];
        let mut record = executed_with_provenance(&hash, text, None, Some("code-old".to_string()));
        record.id = "ev-report-rewrite".to_string();
        let before = record.clone();
        let current = vec![CurrentCriterion {
            index: 1,
            text: text.to_string(),
        }];
        let report = build_report_with_freshness_and_rewrites(
            "TASK-1",
            None,
            "To Do",
            &current,
            std::slice::from_ref(&record),
            |_| ArtifactState::Unchecked,
            Some("code-new".to_string()),
            None,
            &rewrites,
        );
        assert_eq!(report.rewrites, rewrites);
        assert!(!report.criteria[0].fulfilled_by_verified_support);
        let support = &report.criteria[0].supports[0];
        assert_eq!(
            support.record, before,
            "the record is preserved verbatim as history"
        );
        assert_eq!(support.record.code_revision.as_deref(), Some("code-old"));
        assert_eq!(
            support.derived_state,
            SupportDerivedState::NeedsRevalidation
        );
        assert_eq!(support.rewrite_status, EvidenceRewriteStatus::Superseded);
        assert_eq!(support.superseded_by.as_deref(), Some("code-new"));
        // The pre-HDB-82 report over the same record still accredits
        // and carries no rewrite exposure.
        let plain = build_report(
            "TASK-1",
            None,
            "To Do",
            &current,
            std::slice::from_ref(&record),
            |_| ArtifactState::Unchecked,
        );
        assert!(plain.criteria[0].fulfilled_by_verified_support);
        assert!(plain.rewrites.is_empty());
        assert_eq!(
            plain.criteria[0].supports[0].rewrite_status,
            EvidenceRewriteStatus::Unknown
        );
    }

    #[test]
    fn amend_journey_revalidates_against_rewritten_revision() {
        // Full amend journey (HDB-161): support executed against the
        // original commit stops accrediting once the captured
        // post-rewrite chain supersedes it, while the record stays
        // preserved verbatim; a fresh execution against the rewritten
        // revision accredits again.
        let text = "Amend journey criterion holds";
        let hash = criterion_identity(text);
        let captured = parse_post_rewrite_pairs("code-old code-amended\ncode-amended code-final\n");
        assert!(captured.diagnostics.is_empty(), "{captured:?}");
        let rewrites = captured.pairs;

        let mut original =
            executed_with_provenance(&hash, text, None, Some("code-old".to_string()));
        original.id = "ev-amend-original".to_string();
        original.validate().expect("valid original support");
        assert_eq!(
            superseded_by(&original, &rewrites).as_deref(),
            Some("code-final"),
            "the terminal follows amend then rebase"
        );
        assert_eq!(
            evidence_rewrite_status(&original, &rewrites),
            EvidenceRewriteStatus::Superseded
        );

        let current = vec![CurrentCriterion {
            index: 1,
            text: text.to_string(),
        }];
        // Before the rewrites are supplied the same record accredits.
        let before = build_report_with_freshness_and_rewrites(
            "TASK-1",
            None,
            "To Do",
            &current,
            std::slice::from_ref(&original),
            |_| ArtifactState::Unchecked,
            Some("code-final".to_string()),
            None,
            &[],
        );
        assert!(before.criteria[0].fulfilled_by_verified_support);
        assert_eq!(
            before.criteria[0].supports[0].derived_state,
            SupportDerivedState::Verified
        );

        // After capture: supersession wins even over a freshness
        // demand the recorded provenance satisfies.
        let satisfied = FreshnessRequirement {
            task_revision: None,
            code_revision: Some("code-old".to_string()),
        };
        let after = build_report_with_freshness_and_rewrites(
            "TASK-1",
            None,
            "To Do",
            &current,
            std::slice::from_ref(&original),
            |_| ArtifactState::Unchecked,
            Some("code-final".to_string()),
            Some(&satisfied),
            &rewrites,
        );
        assert!(!after.criteria[0].fulfilled_by_verified_support);
        let stale = &after.criteria[0].supports[0];
        assert_eq!(stale.record, original, "the record is preserved verbatim");
        assert_eq!(stale.derived_state, SupportDerivedState::NeedsRevalidation);
        assert_eq!(stale.rewrite_status, EvidenceRewriteStatus::Superseded);
        assert_eq!(stale.superseded_by.as_deref(), Some("code-final"));

        // A fresh execution against the rewritten revision accredits.
        let mut fresh = executed_with_provenance(&hash, text, None, Some("code-final".to_string()));
        fresh.id = "ev-amend-fresh".to_string();
        let recovered = build_report_with_freshness_and_rewrites(
            "TASK-1",
            None,
            "To Do",
            &current,
            &[original, fresh],
            |_| ArtifactState::Unchecked,
            Some("code-final".to_string()),
            None,
            &rewrites,
        );
        assert!(recovered.criteria[0].fulfilled_by_verified_support);
        let states: Vec<SupportDerivedState> = recovered.criteria[0]
            .supports
            .iter()
            .map(|support| support.derived_state)
            .collect();
        assert!(
            states.contains(&SupportDerivedState::NeedsRevalidation),
            "{states:?}"
        );
        assert!(
            states.contains(&SupportDerivedState::Verified),
            "{states:?}"
        );
    }
}
