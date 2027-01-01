//! Record vocabulary and validation (HDB-161 extraction): the
//! durable record shapes, their hygiene rules and the revision
//! provenance every record carries.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::criterion::{criterion_identity, is_sha256_hex, normalize_criterion_text};
use super::EVIDENCE_SCHEMA_VERSION;
use crate::claims::VerifiedPrincipal;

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

/// How a locally executed verification command terminated. A
/// timeout or an output-limit overrun is a fail-closed outcome, never
/// a pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunTermination {
    /// The process exited on its own with an exit code.
    Exited,
    /// The declared time limit elapsed and the process group was killed.
    TimedOut,
    /// The declared output byte limit was exceeded and the process group was killed.
    OutputLimitExceeded,
    /// The command could not be spawned at all.
    SpawnFailed,
}

impl RunTermination {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exited => "exited",
            Self::TimedOut => "timed-out",
            Self::OutputLimitExceeded => "output-limit-exceeded",
            Self::SpawnFailed => "spawn-failed",
        }
    }

    /// Parses a wire name; unknown names are rejected.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "exited" => Some(Self::Exited),
            "timed-out" => Some(Self::TimedOut),
            "output-limit-exceeded" => Some(Self::OutputLimitExceeded),
            "spawn-failed" => Some(Self::SpawnFailed),
            _ => None,
        }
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

pub(super) const MAX_TEXT_FIELD_LEN: usize = 2048;
const MAX_LOCATOR_LEN: usize = 4096;

pub(super) fn is_clean_token(value: &str, max: usize) -> bool {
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
    /// Wall-clock duration of the executed command in milliseconds,
    /// when the support was produced by a local run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// SHA-256 hex of the captured command output (stdout followed by
    /// stderr), when the support was produced by a local run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_digest: Option<String>,
    /// Idempotent receipt identity of the local run, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_id: Option<String>,
    /// How the locally executed command terminated, when run here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub termination: Option<RunTermination>,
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
        if self
            .output_digest
            .as_deref()
            .is_some_and(|digest| !is_sha256_hex(digest))
        {
            return Err(EvidenceError::InvalidField("outputDigest"));
        }
        if !is_optional_clean(&self.receipt_id, 512) {
            return Err(EvidenceError::InvalidField("receiptId"));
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
