//! Fabric control adapter contract (HDB-38 / INT-02).
//!
//! Typed mirror of the pinned Fabric northbound control API v1
//! (`pipelinek.fabric.control.v1`, proto revision
//! [`FABRIC_PROTO_REVISION`]): `StartRun`/`StartReexecutableRun`,
//! paginated `ObserveRun`, conditional `GetRunStatus`, `ReadCustody`
//! and the `ReportPublished` projection fact. This module is pure:
//! it defines the wire-shaped DTOs with the proto's exact field
//! names, Boards' own persisted mapping, the observation cursor
//! ledger (resume, order, coverage, dedup and visible gaps) and the
//! declared-reference conversion for publications. Transport lives
//! behind a driver seam in the application crate; nothing here
//! dials a network and nothing here starts a run by observing one.
//!
//! Identity discipline (AC1): `command_id`, Fabric `run_id`,
//! `producer_run_id`, `publication_id`, `capture_id` and member
//! `sha256` are distinct typed identities. Equal text in different
//! slots never collapses: every stable key carries its kind prefix.
//! A fact's position identity is `(origin, sequence)`; origin is
//! the proto's `FactOrigin` ADT and a missing origin decodes as
//! `Unknown` (never silently `FabricOnly`), per the proto.
//!
//! Route discipline (AC6 / HB3-01): observing a run never
//! authorizes starting one. A start request is buildable only with
//! a configured endpoint and a current authorization, and never
//! for a `Factory`-route `ExecutionRequest`: work already sent to
//! Factory is observed, not re-started by Boards.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::evidence::{
    criterion_identity, is_sha256_hex, sha256_hex, EvidenceRecord, ExecutionResult, KnowledgeClass,
    RecordKind, RecordOrigin,
};
use crate::execution::{ExecutionRequest, ExecutionRoute, WorkOrderRef};
use crate::extension::TaskIdentity;
use crate::{DelegationGrant, VerifiedPrincipal};

/// Pinned Fabric control proto revision these DTOs mirror.
pub const FABRIC_PROTO_REVISION: &str = "7f9da6bf505add115a3eb386b913135f66fbea59";

/// Pinned proto path inside the Fabric repository.
pub const FABRIC_PROTO_PATH: &str =
    "adapters/control-api/proto/src/main/proto/fabric_control.proto";

/// Schema identifier of Boards' own Fabric mapping DTO.
pub const FABRIC_MAPPING_SCHEMA_VERSION: &str = "hodei-boards/fabric-mapping@1";

/// Runtime label recorded for Fabric-owned runs.
pub const FABRIC_RUNTIME: &str = "pipelinek-fabric";

const MAX_ID_LEN: usize = 512;
const MAX_TEXT_LEN: usize = 2048;

fn is_clean_token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
        && value.trim() == value
}

fn is_optional_clean(value: &Option<String>, max: usize) -> bool {
    value
        .as_deref()
        .is_none_or(|text| is_clean_token(text, max))
}

/// Failure of Fabric adapter contract validation or construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FabricError {
    /// A field failed hygiene or a cross-field invariant.
    InvalidField(&'static str),
    /// The mapping schema version is not interpreted here.
    UnsupportedVersion(String),
    /// A fact or page named a different Fabric run than the mapping.
    ForeignRun,
    /// Start refused: the request's only route is Factory (AC6).
    FactoryRouteForbidden,
    /// Start refused: no current authorization was presented (AC6).
    StartNotAuthorized,
    /// Start refused: no Fabric endpoint is configured (AC5/AC6).
    NoEndpointConfigured,
}

impl fmt::Display for FabricError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidField(field) => write!(f, "invalid fabric field {field}"),
            Self::UnsupportedVersion(version) => write!(f, "unsupported fabric schema {version}"),
            Self::ForeignRun => f.write_str("fabric fact belongs to a foreign run"),
            Self::FactoryRouteForbidden => {
                f.write_str("fabric start forbidden on the Factory route (observe only)")
            }
            Self::StartNotAuthorized => f.write_str("fabric start not authorized"),
            Self::NoEndpointConfigured => f.write_str("no fabric endpoint configured"),
        }
    }
}

impl std::error::Error for FabricError {}

fn invalid(field: &'static str) -> FabricError {
    FabricError::InvalidField(field)
}

/// Kind of a typed Fabric identity. The kind is part of the identity:
/// the same text under two kinds is two different identities (AC1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FabricIdentityKind {
    /// Caller's idempotent command identity (`StartRunRequest.command_id`).
    CommandId,
    /// Fabric-minted run identity (envelope/page `run_id`).
    FabricRunId,
    /// Producer's own run identity (`PipelineKProducer.producer_run_id`).
    ProducerRunId,
    /// Bundle identity (`ReportBundle.publication_id`).
    PublicationId,
    /// Capture receipt identity (`ReportMember.capture_id`).
    CaptureId,
    /// Member digest, bare lowercase hex (`ReportMember.sha256`).
    Sha256,
}

impl FabricIdentityKind {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CommandId => "command-id",
            Self::FabricRunId => "fabric-run-id",
            Self::ProducerRunId => "producer-run-id",
            Self::PublicationId => "publication-id",
            Self::CaptureId => "capture-id",
            Self::Sha256 => "sha256",
        }
    }
}

/// One typed Fabric identity: kind plus value, never value alone.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricIdentity {
    /// Which identity vocabulary the value belongs to.
    pub kind: FabricIdentityKind,
    /// The provider's own text for that identity.
    pub value: String,
}

impl FabricIdentity {
    fn build(kind: FabricIdentityKind, value: impl Into<String>) -> Result<Self, FabricError> {
        let value = value.into();
        let field = match kind {
            FabricIdentityKind::CommandId => "commandId",
            FabricIdentityKind::FabricRunId => "fabricRunId",
            FabricIdentityKind::ProducerRunId => "producerRunId",
            FabricIdentityKind::PublicationId => "publicationId",
            FabricIdentityKind::CaptureId => "captureId",
            FabricIdentityKind::Sha256 => "sha256",
        };
        if !is_clean_token(&value, MAX_ID_LEN) {
            return Err(invalid(field));
        }
        if kind == FabricIdentityKind::Sha256 && !is_sha256_hex(&value) {
            return Err(invalid("sha256"));
        }
        Ok(Self { kind, value })
    }

    /// The caller's command identity for one start.
    pub fn command_id(value: impl Into<String>) -> Result<Self, FabricError> {
        Self::build(FabricIdentityKind::CommandId, value)
    }

    /// Fabric's own run identity.
    pub fn fabric_run_id(value: impl Into<String>) -> Result<Self, FabricError> {
        Self::build(FabricIdentityKind::FabricRunId, value)
    }

    /// A producer's run identity, distinct from the Fabric run id
    /// even when the texts happen to be equal.
    pub fn producer_run_id(value: impl Into<String>) -> Result<Self, FabricError> {
        Self::build(FabricIdentityKind::ProducerRunId, value)
    }

    /// A report bundle's publication identity.
    pub fn publication_id(value: impl Into<String>) -> Result<Self, FabricError> {
        Self::build(FabricIdentityKind::PublicationId, value)
    }

    /// A capture receipt identity for one bundle member.
    pub fn capture_id(value: impl Into<String>) -> Result<Self, FabricError> {
        Self::build(FabricIdentityKind::CaptureId, value)
    }

    /// A member digest in the proto's bare lowercase-hex form.
    /// The prefixed `sha256:<hex>` form belongs to other fields and
    /// is normalized only when matching custody digests.
    pub fn sha256(value: impl Into<String>) -> Result<Self, FabricError> {
        Self::build(FabricIdentityKind::Sha256, value)
    }

    /// Kind-prefixed stable key. Two identities share a key only
    /// when both kind and value match, so textual coincidence
    /// across kinds can never merge them (AC1).
    #[must_use]
    pub fn stable_key(&self) -> String {
        format!("{}:{}", self.kind.as_str(), self.value)
    }

    fn validate(&self) -> Result<(), FabricError> {
        Self::build(self.kind, self.value.clone())?;
        Ok(())
    }
}

/// Origin of one projection fact: the proto `FactOrigin` oneof
/// (`FactEnvelope` fields 5/6/7). A fact with no origin on the wire
/// decodes as `Unknown`, exactly as the proto prescribes; `Unknown`
/// is never coerced to `FabricOnly`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum FabricFactOrigin {
    /// Translated from a producer event; carries the producer's id,
    /// distinct from the envelope's Fabric `run_id`.
    FromProducer {
        /// The producer's run identity text.
        producer_run_id: String,
    },
    /// Minted by Fabric itself; there is no producer id.
    FabricOnly,
    /// Producer cannot be confirmed (legacy facts). Explicit and
    /// distinct from `FabricOnly`, never merged with it.
    Unknown,
}

impl FabricFactOrigin {
    /// Typed stable key for dedup/coverage, scoped by the run:
    /// `producer-run-id:<id>`, `fabric-only:<run_id>` or
    /// `unknown:<run_id>`. A producer id equal to the Fabric run id
    /// still keys apart from both Fabric-side origins (AC1/AC2).
    #[must_use]
    pub fn stable_key(&self, fabric_run_id: &str) -> String {
        match self {
            Self::FromProducer { producer_run_id } => {
                FabricIdentityKind::ProducerRunId.as_str().to_string() + ":" + producer_run_id
            }
            Self::FabricOnly => format!("fabric-only:{fabric_run_id}"),
            Self::Unknown => format!("unknown:{fabric_run_id}"),
        }
    }

    /// The producer identity when the fact was translated from one.
    #[must_use]
    pub fn producer_run_id(&self) -> Option<&str> {
        match self {
            Self::FromProducer { producer_run_id } => Some(producer_run_id),
            Self::FabricOnly | Self::Unknown => None,
        }
    }
}

impl Default for FabricFactOrigin {
    fn default() -> Self {
        Self::Unknown
    }
}

/// Position identity of one fact: `(origin, sequence)`. Re-delivery
/// of the same fact deduplicates on exactly this pair; the same
/// sequence under a different origin is a different fact (AC2).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricFactIdentity {
    /// Typed origin stable key (see [`FabricFactOrigin::stable_key`]).
    pub origin_key: String,
    /// Fact stream sequence from the envelope.
    pub sequence: i64,
}

impl FabricFactIdentity {
    /// Kind-prefixed stable key for durable storage.
    #[must_use]
    pub fn stable_key(&self) -> String {
        format!("fact:{}:seq:{}", self.origin_key, self.sequence)
    }
}

/// Causation of one fact: the proto `FactCausation` oneof. Only the
/// correlation text is interpreted here (our `StartRun` correlation
/// lands in `command-issued` facts); the rest is preserved verbatim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum FabricFactCausation {
    /// Caused by a command carrying this correlation.
    CommandIssued {
        /// `CommandIssued.correlation` text.
        correlation: String,
    },
    /// Caused by the preceding fact at this sequence.
    PrecedingFact {
        /// Preceding fact sequence.
        sequence: i64,
    },
    /// Caused by something outside the run's stream.
    ExternalSignal {
        /// Opaque external reference (username, worker id, ticket).
        reference: String,
    },
}

/// The envelope every projection fact carries, declared once in the
/// proto and mirrored once here: Fabric `run_id`, `sequence`,
/// observation instant, causation and origin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricFactEnvelope {
    /// Fabric run identity (field 1).
    pub run_id: String,
    /// Position in the fact stream (field 2).
    pub sequence: i64,
    /// Observation instant as Unix seconds when known (field 3 is a
    /// protobuf timestamp; absent is absent, never epoch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_unix: Option<i64>,
    /// Causation arm, when the fact carries one (field 4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caused_by: Option<FabricFactCausation>,
    /// Origin arm (fields 5-7); absent decodes as `Unknown`.
    #[serde(default, skip_serializing_if = "FabricFactOrigin::is_unknown")]
    pub origin: FabricFactOrigin,
}

impl FabricFactOrigin {
    fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown)
    }
}

impl FabricFactEnvelope {
    /// Position identity of this fact.
    #[must_use]
    pub fn identity(&self) -> FabricFactIdentity {
        FabricFactIdentity {
            origin_key: self.origin.stable_key(&self.run_id),
            sequence: self.sequence,
        }
    }

    fn validate(&self) -> Result<(), FabricError> {
        if !is_clean_token(&self.run_id, MAX_ID_LEN) {
            return Err(invalid("run_id"));
        }
        if self.sequence < 1 {
            return Err(invalid("sequence"));
        }
        if let Some(caused) = &self.caused_by {
            let text = match caused {
                FabricFactCausation::CommandIssued { correlation } => correlation.as_str(),
                FabricFactCausation::ExternalSignal { reference } => reference.as_str(),
                FabricFactCausation::PrecedingFact { .. } => "",
            };
            if !text.is_empty() && text.len() > MAX_TEXT_LEN {
                return Err(invalid("caused_by"));
            }
        }
        if let Some(producer) = self.origin.producer_run_id() {
            if !is_clean_token(producer, MAX_ID_LEN) {
                return Err(invalid("producer_run_id"));
            }
        }
        Ok(())
    }
}

/// External reference as the proto carries it (`ExternalRef`:
/// `system` + `reference`). It exists on `RunRegistration` and on
/// artifact projections — never on `StartRunRequest`, which this
/// adapter never pretends otherwise (AC3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricExternalRef {
    /// Owning system name.
    pub system: String,
    /// Reference inside that system.
    pub reference: String,
}

/// Outcome declared by a report step (`ReportPublished.Outcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FabricReportOutcome {
    /// The step says it published a bundle.
    Published,
    /// The step skipped the report (`bundle` is unset then).
    Skipped,
    /// The step failed to publish.
    Failed,
    /// No outcome stated (`OUTCOME_UNSPECIFIED` on the wire).
    Unspecified,
}

impl FabricReportOutcome {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Published => "published",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
            Self::Unspecified => "unspecified",
        }
    }
}

/// One file of a published bundle as the capture receipt states it
/// (`ReportMember`): `sha256` is bare lowercase hex and `capture_id`
/// is optional — absent stays absent, never invented.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricReportMember {
    /// Bundle-relative path.
    pub rel_path: String,
    /// Bare lowercase-hex SHA-256 of the member bytes.
    pub sha256: String,
    /// Member size in bytes as declared.
    pub size_bytes: i64,
    /// Capture receipt identity, when the capture stated one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_id: Option<String>,
}

impl FabricReportMember {
    fn validate(&self) -> Result<(), FabricError> {
        if self.rel_path.is_empty()
            || self.rel_path.len() > MAX_TEXT_LEN
            || self.rel_path.chars().any(char::is_control)
        {
            return Err(invalid("rel_path"));
        }
        if !is_sha256_hex(&self.sha256) {
            return Err(invalid("sha256"));
        }
        if self.size_bytes < 0 {
            return Err(invalid("size_bytes"));
        }
        if !is_optional_clean(&self.capture_id, MAX_ID_LEN) {
            return Err(invalid("capture_id"));
        }
        Ok(())
    }
}

/// Declared bundle manifest (`ReportBundle`). What the step declared
/// is not what Fabric Core can open: this is a manifest, not custody.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricReportBundle {
    /// Publication identity minted for this bundle.
    pub publication_id: String,
    /// Bundle format text as declared.
    pub format: String,
    /// Entry points as declared.
    #[serde(default)]
    pub entry_points: Vec<String>,
    /// Member files as declared.
    #[serde(default)]
    pub members: Vec<FabricReportMember>,
}

impl FabricReportBundle {
    fn validate(&self) -> Result<(), FabricError> {
        if !is_clean_token(&self.publication_id, MAX_ID_LEN) {
            return Err(invalid("publication_id"));
        }
        if self.format.len() > MAX_TEXT_LEN || self.format.chars().any(char::is_control) {
            return Err(invalid("format"));
        }
        for entry in &self.entry_points {
            if entry.len() > MAX_TEXT_LEN || entry.chars().any(char::is_control) {
                return Err(invalid("entry_points"));
            }
        }
        for member in &self.members {
            member.validate()?;
        }
        Ok(())
    }
}

/// What a report step said it did (`ReportPublished`, fact arm 17).
/// `bundle` is unset for a skip, a failure, and a runtime that
/// published without naming a publication; the reader never
/// invents one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricReportPublished {
    /// Report name as declared by the step.
    pub name: String,
    /// Declared outcome.
    pub outcome: FabricReportOutcome,
    /// Stage that ran the step, when stated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_id: Option<String>,
    /// Producer's reason text, when stated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Declared bundle manifest, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<FabricReportBundle>,
}

impl FabricReportPublished {
    fn validate(&self) -> Result<(), FabricError> {
        if self.name.is_empty()
            || self.name.len() > MAX_TEXT_LEN
            || self.name.chars().any(char::is_control)
        {
            return Err(invalid("name"));
        }
        if !is_optional_clean(&self.stage_id, MAX_ID_LEN) {
            return Err(invalid("stage_id"));
        }
        if let Some(reason) = &self.reason {
            if reason.len() > MAX_TEXT_LEN || reason.chars().any(char::is_control) {
                return Err(invalid("reason"));
            }
        }
        if let Some(bundle) = &self.bundle {
            bundle.validate()?;
        }
        Ok(())
    }
}

/// One observed projection fact: shared envelope plus the fact arm
/// name from the proto oneof (`run_registered`, `report_published`,
/// …). Only the arms this adapter interprets carry a payload here;
/// every other arm name is preserved verbatim as observed, never
/// folded into run state by Boards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricProjectionFact {
    /// Shared envelope (field 1).
    pub envelope: FabricFactEnvelope,
    /// Fact arm name as observed on the wire.
    pub fact_kind: String,
    /// `ReportPublished` payload; present exactly on that arm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_published: Option<FabricReportPublished>,
    /// `RunRegistration.external_refs`, preserved when a
    /// `run_registered` fact carries them. Declared references
    /// only: they are never forwarded into a start request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_refs: Vec<FabricExternalRef>,
}

impl FabricProjectionFact {
    fn validate(&self) -> Result<(), FabricError> {
        self.envelope.validate()?;
        if !is_clean_token(&self.fact_kind, 128) {
            return Err(invalid("fact_kind"));
        }
        if let Some(report) = &self.report_published {
            if self.fact_kind != "report_published" {
                return Err(invalid("report_published"));
            }
            report.validate()?;
        }
        for reference in &self.external_refs {
            if reference.system.len() > 256
                || reference.reference.len() > MAX_TEXT_LEN
                || reference
                    .system
                    .chars()
                    .chain(reference.reference.chars())
                    .any(char::is_control)
            {
                return Err(invalid("external_refs"));
            }
        }
        Ok(())
    }
}

/// One `ObserveRun` page (`FactPage`): `complete` distinguishes the
/// last page from the last page so far; a reader without it would
/// poll forever or, worse, call a live stream finished.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricFactPage {
    /// Fabric run this page belongs to.
    pub run_id: String,
    /// Facts in wire order for this page.
    #[serde(default)]
    pub facts: Vec<FabricProjectionFact>,
    /// Opaque token for the next `ObserveRun` call, when stated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_page_token: Option<String>,
    /// Whether this is the stream's last page (so far is false).
    pub complete: bool,
    /// Page encoding version as declared by the server.
    #[serde(default)]
    pub version: i32,
}

impl FabricFactPage {
    fn validate(&self) -> Result<(), FabricError> {
        if !is_clean_token(&self.run_id, MAX_ID_LEN) {
            return Err(invalid("run_id"));
        }
        for fact in &self.facts {
            fact.validate()?;
            if fact.envelope.run_id != self.run_id {
                return Err(FabricError::ForeignRun);
            }
        }
        Ok(())
    }
}

/// The five `FactReadRefused` arms, mirrored one-to-one. A refusal
/// is a body on this surface, never a transport status: the caller
/// can tell "cursor below the start" from "Fabric unreachable".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FabricFactReadRefusal {
    /// The run is unknown to the server.
    #[serde(rename = "unknown_run")]
    UnknownRun {
        /// Run that was asked about.
        run_id: String,
    },
    /// The cursor precedes the stream start; both bounds travel.
    #[serde(rename = "cursor_before_start")]
    CursorBeforeStart {
        /// Cursor that was asked from.
        after_sequence: i64,
        /// First sequence the stream holds.
        first_sequence: i64,
    },
    /// A limit of zero or less was asked.
    #[serde(rename = "non_positive_limit")]
    NonPositiveLimit {
        /// Limit that was asked.
        limit: i32,
    },
    /// An event kind this build cannot map; resume point travels.
    #[serde(rename = "unmapped_event")]
    UnmappedEvent {
        /// Run whose stream was read.
        run_id: String,
        /// Sequence to resume after.
        after_sequence: i64,
        /// Unmapped event kind text.
        kind: String,
    },
    /// An event version newer than this build reads.
    #[serde(rename = "event_version_too_new")]
    EventVersionTooNew {
        /// Run whose stream was read.
        run_id: String,
        /// Sequence to resume after.
        after_sequence: i64,
        /// Event version that was too new.
        event_version: i32,
        /// Event kind text.
        kind: String,
    },
}

impl FabricFactReadRefusal {
    /// Canonical tag of the refusal arm.
    #[must_use]
    pub const fn tag(&self) -> &'static str {
        match self {
            Self::UnknownRun { .. } => "unknown_run",
            Self::CursorBeforeStart { .. } => "cursor_before_start",
            Self::NonPositiveLimit { .. } => "non_positive_limit",
            Self::UnmappedEvent { .. } => "unmapped_event",
            Self::EventVersionTooNew { .. } => "event_version_too_new",
        }
    }
}

/// `ObserveRunReply`: a page or a typed refusal, never both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FabricObserveReply {
    /// One fact page.
    #[serde(rename = "page")]
    Page(FabricFactPage),
    /// Typed refusal body.
    #[serde(rename = "refused")]
    Refused(FabricFactReadRefusal),
}

/// Whether a started run may be executed again when its worker is
/// lost (`StartRunRequest.reexecution`, field 7). Absent on the wire
/// reads as not tolerated, so the start builder always states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FabricReexecution {
    /// `REEXECUTION_NOT_TOLERATED` (the proto3 zero).
    #[default]
    NotTolerated,
    /// `REEXECUTION_TOLERATED`; only the dedicated
    /// `StartReexecutableRun` RPC may carry this tolerance.
    Tolerated,
}

/// One closed parameter value (`RunParameter` oneof). A credential
/// value is a reference the server resolves, never a secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FabricParameterValue {
    /// `text` arm.
    #[serde(rename = "text")]
    Text {
        /// Text value.
        value: String,
    },
    /// `choice` arm.
    #[serde(rename = "choice")]
    Choice {
        /// Chosen value.
        value: String,
        /// Declared choices.
        choices: Vec<String>,
    },
    /// `flag` arm.
    #[serde(rename = "flag")]
    Flag {
        /// Whether the flag is enabled.
        enabled: bool,
    },
    /// `credential` arm: a secret reference handle.
    #[serde(rename = "credential")]
    Credential {
        /// Secret reference name.
        secret_ref: String,
    },
}

/// One named run parameter (`RunParameter`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricRunParameter {
    /// Parameter name.
    pub name: String,
    /// Closed value arm, flattened as the proto oneof.
    #[serde(flatten)]
    pub value: FabricParameterValue,
}

/// `StartRunRequest` with exactly the pinned proto's fields:
/// `pipeline_key` (1), `display_name` (2), `parameters` (3),
/// optional `correlation` (4), `command_id` (5), optional `job_id`
/// (6) and `reexecution` (7). There is no `external_refs` field on
/// this message in the proto, and this type has none either (AC3):
/// Boards' binding travels in its own mapping, keyed by
/// `command_id` + `correlation`, never smuggled into the request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricStartRunRequest {
    /// Pipeline to run (field 1).
    pub pipeline_key: String,
    /// Human display name (field 2).
    pub display_name: String,
    /// Run parameters (field 3).
    #[serde(default)]
    pub parameters: Vec<FabricRunParameter>,
    /// Caller correlation, absent rather than empty (field 4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation: Option<String>,
    /// Caller's idempotent command identity (field 5): the same id
    /// sent twice is answered with the first admitted run.
    pub command_id: String,
    /// Caller's opaque job identity, when it has one (field 6).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// Re-execution tolerance (field 7).
    #[serde(default)]
    pub reexecution: FabricReexecution,
}

impl FabricStartRunRequest {
    /// RPC that must carry this request: the tolerated form is its
    /// own method so an older server answers UNIMPLEMENTED and
    /// starts nothing instead of silently dropping the tolerance.
    #[must_use]
    pub const fn rpc_name(&self) -> &'static str {
        match self.reexecution {
            FabricReexecution::NotTolerated => "StartRun",
            FabricReexecution::Tolerated => "StartReexecutableRun",
        }
    }

    fn validate(&self) -> Result<(), FabricError> {
        if !is_clean_token(&self.pipeline_key, MAX_ID_LEN) {
            return Err(invalid("pipeline_key"));
        }
        if self.display_name.len() > MAX_TEXT_LEN || self.display_name.chars().any(char::is_control)
        {
            return Err(invalid("display_name"));
        }
        if !is_clean_token(&self.command_id, MAX_ID_LEN) {
            return Err(invalid("command_id"));
        }
        if !is_optional_clean(&self.correlation, MAX_ID_LEN) {
            return Err(invalid("correlation"));
        }
        if !is_optional_clean(&self.job_id, MAX_ID_LEN) {
            return Err(invalid("job_id"));
        }
        Ok(())
    }
}

/// Typed command refusal body (`Rejection`): a value, never a
/// transport status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricRejection {
    /// Refusal arm: `not-found`, `conflict`, `not-permitted` or
    /// `unsupported-version`.
    pub kind: String,
    /// Identity the refusal names, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Producer's detail text, when stated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// `CommandReply`: Fabric-assigned run id, or a typed refusal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FabricCommandReply {
    /// Run admitted; Fabric minted this id (field 1, a string).
    #[serde(rename = "accepted_run_id")]
    Accepted(String),
    /// Command refused in the body (field 2).
    #[serde(rename = "rejected")]
    Rejected(FabricRejection),
}

/// Current start capability presented by the caller (AC6). Both
/// halves must hold: an endpoint must be configured and the caller
/// must present a current authorization decision. Observation has
/// no counterpart of this type: watching never grants starting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FabricStartAuthorization {
    /// A Fabric endpoint is configured for this profile.
    pub endpoint_configured: bool,
    /// The caller is currently authorized to start runs.
    pub authorized: bool,
}

/// Caller-supplied start content, kept apart from the mapping so
/// the builder alone decides which proto fields get populated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FabricStartSpec {
    /// Pipeline key to run.
    pub pipeline_key: String,
    /// Human display name.
    pub display_name: String,
    /// Run parameters.
    pub parameters: Vec<FabricRunParameter>,
    /// Opaque job identity, when the caller has one.
    pub job_id: Option<String>,
    /// Re-execution tolerance.
    pub reexecution: FabricReexecution,
}

/// Boards' persisted Fabric mapping for one issued
/// [`ExecutionRequest`]: source/task identity, task revision and
/// criterion binding, requester/effective actor/delegation and the
/// Factory work-order reference as distinct references, plus the
/// Fabric-side `command_id` and `correlation` this adapter owns.
/// The Fabric `run_id` is linked separately once observed or
/// admitted; it is never derived from any of these texts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricMapping {
    /// Schema identifier; only `FABRIC_MAPPING_SCHEMA_VERSION`.
    pub schema_version: String,
    /// Boards source HRN the mapping is stored under.
    pub source_key: String,
    /// `ExecutionRequest.request_id` this mapping binds.
    pub request_id: String,
    /// Task identity (account, source, visible task, incarnation).
    pub identity: TaskIdentity,
    /// Task revision bound at issuance.
    pub task_revision: String,
    /// Criterion identity bound at issuance.
    pub criterion_hash: String,
    /// Criterion text snapshot bound at issuance.
    pub criterion_text: String,
    /// Who asked for the execution; distinct from the actor.
    pub requester: VerifiedPrincipal,
    /// Actor in whose name work runs; distinct from the requester.
    pub effective_actor: VerifiedPrincipal,
    /// Verified delegation, when the request was delegated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegation: Option<DelegationGrant>,
    /// The request's single route, stated so the start guard can
    /// refuse Factory-route starts (AC6).
    pub route: ExecutionRoute,
    /// Factory work order linked by the request, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_order_ref: Option<WorkOrderRef>,
    /// Fabric command identity derived from the canonical request.
    pub command_id: String,
    /// Correlation sent on our starts; echoes in command-issued
    /// facts. Equal to the request id by construction, and still a
    /// distinct field from it.
    pub correlation: String,
    /// Pinned proto revision this mapping interprets against.
    pub proto_revision: String,
}

impl FabricMapping {
    /// Builds the mapping for one issued request. `command_id` is
    /// the digest of the canonical request bytes, so the same
    /// request content always derives the same command identity
    /// and any content change derives a different one.
    #[must_use]
    pub fn for_request(request: &ExecutionRequest, source_key: impl Into<String>) -> Self {
        let digest = sha256_hex(&request.canonical_json());
        Self {
            schema_version: FABRIC_MAPPING_SCHEMA_VERSION.to_string(),
            source_key: source_key.into(),
            request_id: request.request_id.clone(),
            identity: request.identity.clone(),
            task_revision: request.task_revision.clone(),
            criterion_hash: request.criterion.criterion_hash.clone(),
            criterion_text: request.criterion.criterion_text.clone(),
            requester: request.requester.clone(),
            effective_actor: request.effective_actor.clone(),
            delegation: request.delegation.clone(),
            route: request.route,
            work_order_ref: request.work_order_ref.clone(),
            command_id: format!("boards-fabric-cmd-{}", &digest[..32]),
            correlation: request.request_id.clone(),
            proto_revision: FABRIC_PROTO_REVISION.to_string(),
        }
    }

    /// Validates schema, binding self-consistency and hygiene.
    pub fn validate(&self) -> Result<(), FabricError> {
        if self.schema_version != FABRIC_MAPPING_SCHEMA_VERSION {
            return Err(FabricError::UnsupportedVersion(self.schema_version.clone()));
        }
        if self.proto_revision != FABRIC_PROTO_REVISION {
            return Err(FabricError::UnsupportedVersion(self.proto_revision.clone()));
        }
        if !is_clean_token(&self.source_key, MAX_TEXT_LEN) {
            return Err(invalid("sourceKey"));
        }
        if !is_clean_token(&self.request_id, MAX_ID_LEN) {
            return Err(invalid("requestId"));
        }
        self.identity.validate().map_err(|_| invalid("identity"))?;
        if !is_sha256_hex(&self.task_revision) {
            return Err(invalid("taskRevision"));
        }
        if criterion_identity(&self.criterion_text) != self.criterion_hash {
            return Err(invalid("criterionHash"));
        }
        if !is_clean_token(&self.command_id, MAX_ID_LEN) {
            return Err(invalid("commandId"));
        }
        if !is_clean_token(&self.correlation, MAX_ID_LEN) {
            return Err(invalid("correlation"));
        }
        if let Some(work_order) = &self.work_order_ref {
            if self.route != ExecutionRoute::Factory {
                return Err(invalid("workOrderRef.route"));
            }
            if !is_clean_token(&work_order.ref_id, MAX_ID_LEN) {
                return Err(invalid("workOrderRef.refId"));
            }
        }
        Ok(())
    }

    /// Canonical compact JSON bytes; the payload identity the
    /// durable store hashes.
    #[must_use]
    pub fn canonical_json(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
}

/// Builds the one start request this adapter may send (AC3/AC6):
/// a `Factory`-route mapping is refused outright (Boards observes
/// Factory work, it never re-starts it), and a start additionally
/// requires a configured endpoint and a current authorization,
/// checked in that order. The request carries only real proto
/// fields; the mapping binding stays in Boards' own record.
pub fn build_start_run_request(
    mapping: &FabricMapping,
    authorization: &FabricStartAuthorization,
    spec: FabricStartSpec,
) -> Result<FabricStartRunRequest, FabricError> {
    mapping.validate()?;
    if mapping.route == ExecutionRoute::Factory {
        return Err(FabricError::FactoryRouteForbidden);
    }
    if !authorization.endpoint_configured {
        return Err(FabricError::NoEndpointConfigured);
    }
    if !authorization.authorized {
        return Err(FabricError::StartNotAuthorized);
    }
    let request = FabricStartRunRequest {
        pipeline_key: spec.pipeline_key,
        display_name: spec.display_name,
        parameters: spec.parameters,
        correlation: Some(mapping.correlation.clone()),
        command_id: mapping.command_id.clone(),
        job_id: spec.job_id,
        reexecution: spec.reexecution,
    };
    request.validate()?;
    Ok(request)
}

/// What one status read covered (`RunStatusCoverageMessage`):
/// `observed_through`/`uncovered_through` and the two booleans are
/// four different facts and travel distinctly, never merged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricStatusCoverage {
    /// Highest sequence the read observed through.
    pub observed_through: i64,
    /// Highest sequence not covered, when the read states one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncovered_through: Option<i64>,
    /// Whether the underlying stream ended.
    pub stream_ended: bool,
    /// Whether the read covered the stream completely.
    pub complete: bool,
}

/// `RunStatusSnapshotMessage`: the snapshot a status page renders,
/// with its compound revision (`f<sequence>.<fingerprint>`)
/// preserved verbatim for freshness comparison.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricRunStatusSnapshot {
    /// Fabric run identity.
    pub run_id: String,
    /// Compound revision text as declared by the server.
    pub revision: String,
    /// Human display name.
    pub display_name: String,
    /// Pipeline key.
    pub pipeline_key: String,
    /// Run state arm name as observed (`queued`, `running`, …).
    pub state: String,
    /// Coverage of this read.
    pub coverage: FabricStatusCoverage,
    /// Phase word, worker and producer statements; absent means
    /// nobody reported them yet, never a route fault.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// Worker identity the run's steps reported, when stated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
    /// Producer identity the run's first signed fact named, when stated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub producer: Option<String>,
}

impl FabricRunStatusSnapshot {
    /// Validates the snapshot's identity and revision fields.
    pub fn validate(&self) -> Result<(), FabricError> {
        if !is_clean_token(&self.run_id, MAX_ID_LEN) {
            return Err(invalid("run_id"));
        }
        if self.revision.is_empty() || self.revision.len() > MAX_TEXT_LEN {
            return Err(invalid("revision"));
        }
        if !is_clean_token(&self.state, 128) {
            return Err(invalid("state"));
        }
        Ok(())
    }
}

/// `GetRunStatusReply`: snapshot, unchanged (no snapshot travels),
/// or a refused read. Absent-run is not a refusal arm here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FabricRunStatusReply {
    /// Fresh snapshot.
    #[serde(rename = "snapshot")]
    Snapshot(FabricRunStatusSnapshot),
    /// The held revision is still current; nothing travels.
    #[serde(rename = "unchanged")]
    Unchanged,
    /// The read itself was refused.
    #[serde(rename = "refused")]
    Refused {
        /// Refusal reason text.
        reason: String,
    },
}

/// One sealed custody object (`CustodyObject` from `ReadCustody`):
/// metadata only. Listing custody never downloads bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricCustodyObject {
    /// Sealed object name inside the run.
    pub name: String,
    /// Digest as the custody record states it (`sha256:<hex>` or
    /// bare hex, normalized only for matching).
    pub digest: String,
    /// Sealed size in bytes.
    pub size_bytes: i64,
    /// Declared external reference, when the record carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<FabricExternalRef>,
    /// Stage that sealed it, when stated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage_id: Option<String>,
}

/// `CustodySnapshot` from `ReadCustody`: sealed objects, held names,
/// and the `takes_more`/`expired` limitations stated as edges.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FabricCustodySnapshot {
    /// Sealed objects the custody record holds.
    #[serde(default)]
    pub sealed: Vec<FabricCustodyObject>,
    /// Names held but not sealed, as stated.
    #[serde(default)]
    pub held: Vec<String>,
    /// More sealed objects exist beyond this snapshot.
    #[serde(default)]
    pub takes_more: bool,
    /// The custody record has expired.
    #[serde(default)]
    pub expired: bool,
}

impl FabricCustodySnapshot {
    /// Whether a sealed object matches a member digest. Accepts
    /// both digest spellings (bare hex and `sha256:`-prefixed);
    /// the member's own bare form is never rewritten.
    #[must_use]
    pub fn seals_digest(&self, bare_sha256: &str) -> bool {
        self.sealed.iter().any(|object| {
            let digest = object
                .digest
                .strip_prefix("sha256:")
                .unwrap_or(&object.digest);
            digest == bare_sha256 && !self.expired
        })
    }
}

/// Coverage verdict over everything observed for one run. Gaps are
/// declared sequence numbers between the lowest and highest
/// observed sequences that no fact filled; they are computed only
/// to be shown, never filled in (AC2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricCoverageReport {
    /// Whether observation is complete: last page complete, no
    /// gaps, and the status read (when held) complete.
    pub complete: bool,
    /// Whether anything about the observation is partial.
    pub partial: bool,
    /// Human-readable partial reasons, each naming its edge.
    pub reasons: Vec<String>,
    /// Missing sequence numbers inside the observed range.
    pub gaps: Vec<i64>,
    /// Whether the observed range was too wide to enumerate gaps;
    /// coverage then stays partial with the range bounds stated.
    pub gaps_truncated: bool,
    /// Lowest observed sequence, when any fact was observed.
    pub observed_from: Option<i64>,
    /// Highest observed sequence, when any fact was observed.
    pub observed_until: Option<i64>,
    /// Observed sequence numbers, sorted and unique.
    pub observed_sequences: Vec<i64>,
    /// Fact count per typed origin stable key.
    pub per_origin: BTreeMap<String, u64>,
    /// Re-deliveries skipped as duplicates.
    pub duplicates_skipped: u64,
    /// `complete` flag of the last ingested page, when any.
    pub last_page_complete: Option<bool>,
    /// Status coverage facts, when a snapshot is held.
    pub status_observed_through: Option<i64>,
    /// Status uncovered bound, when stated.
    pub status_uncovered_through: Option<i64>,
    /// Status stream-ended flag, when a snapshot is held.
    pub status_stream_ended: Option<bool>,
    /// Status completeness, when a snapshot is held.
    pub status_complete: Option<bool>,
}

/// Missing sequence numbers strictly between min and max observed.
/// Pure display arithmetic: nothing is synthesized for a gap.
#[must_use]
pub fn sequence_gaps(observed: &BTreeSet<i64>) -> Vec<i64> {
    let (Some(min), Some(max)) = (observed.iter().next(), observed.iter().next_back()) else {
        return Vec::new();
    };
    if max.saturating_sub(*min) > 100_000 {
        // Refuse to materialize an unbounded range; the caller
        // still sees partial coverage via the range bounds.
        return Vec::new();
    }
    (*min..=*max)
        .filter(|value| !observed.contains(value))
        .collect()
}

/// Boards' observation ledger for one mapped run: the persisted
/// cursor (`next_page_token`), pages ingested, every fact identity
/// seen (for `(origin, sequence)` dedup) and whether the last page
/// declared the stream complete. This is the resumable state:
/// a fresh adapter instance reloads it and the next `ObserveRun`
/// call continues after the stored token (AC2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricCursorLedger {
    /// Mapping request this ledger belongs to.
    pub request_id: String,
    /// Fabric run being observed, once linked.
    pub fabric_run_id: Option<String>,
    /// Token for the next `ObserveRun` call; `None` before the
    /// first page (from the start) and after a tokenless page.
    pub next_page_token: Option<String>,
    /// Pages ingested so far.
    pub pages_ingested: u64,
    /// `complete` flag of the most recently ingested page.
    pub complete: bool,
    /// Every fact identity ingested, in arrival order.
    pub fact_identities: Vec<FabricFactIdentity>,
    /// Re-delivered facts skipped as duplicates.
    pub duplicates_skipped: u64,
}

impl FabricCursorLedger {
    /// Empty ledger for one request (from the start).
    #[must_use]
    pub fn new(request_id: impl Into<String>) -> Self {
        Self {
            request_id: request_id.into(),
            fabric_run_id: None,
            next_page_token: None,
            pages_ingested: 0,
            complete: false,
            fact_identities: Vec::new(),
            duplicates_skipped: 0,
        }
    }

    /// Ingests one page: validates run ownership, deduplicates by
    /// `(origin, sequence)`, advances the cursor to the page token
    /// and reports coverage after ingestion. Facts keep arrival
    /// order here; projections sort by sequence for display, and
    /// gaps stay visible either way (AC2). A foreign page is
    /// refused whole: no fact and no cursor movement is recorded.
    pub fn ingest_page(
        &mut self,
        page: &FabricFactPage,
        expected_run_id: Option<&str>,
    ) -> Result<FabricPageIngestReport, FabricError> {
        page.validate()?;
        if let Some(expected) = expected_run_id {
            if page.run_id != expected {
                return Err(FabricError::ForeignRun);
            }
        }
        if let Some(ledger_run) = &self.fabric_run_id {
            if ledger_run != &page.run_id {
                return Err(FabricError::ForeignRun);
            }
        }
        let mut seen: BTreeSet<FabricFactIdentity> = self.fact_identities.iter().cloned().collect();
        let mut new_facts = Vec::new();
        let mut duplicates = 0u64;
        for fact in &page.facts {
            let identity = fact.envelope.identity();
            if seen.insert(identity.clone()) {
                new_facts.push(identity);
            } else {
                duplicates += 1;
            }
        }
        self.fabric_run_id = Some(page.run_id.clone());
        self.fact_identities.extend(new_facts.iter().cloned());
        self.duplicates_skipped += duplicates;
        self.pages_ingested += 1;
        self.next_page_token = page.next_page_token.clone();
        self.complete = page.complete;
        Ok(FabricPageIngestReport {
            new_identities: new_facts,
            duplicate_count: duplicates,
            coverage: self.coverage(None),
        })
    }

    /// Facts that a page delivery would add, without mutating the
    /// ledger. Used by the durable service to write fact records
    /// exactly once per identity.
    #[must_use]
    pub fn pending_identities(&self, page: &FabricFactPage) -> Vec<FabricFactIdentity> {
        let seen: BTreeSet<&FabricFactIdentity> = self.fact_identities.iter().collect();
        let mut fresh: BTreeSet<FabricFactIdentity> = BTreeSet::new();
        let mut out = Vec::new();
        for fact in &page.facts {
            let identity = fact.envelope.identity();
            if !seen.contains(&identity) && fresh.insert(identity.clone()) {
                out.push(identity);
            }
        }
        out
    }

    /// Coverage over the ledger plus an optional held status
    /// snapshot. Complete only when the last page said complete,
    /// no sequence gap exists, and a held status (if any) also
    /// says complete with nothing uncovered.
    #[must_use]
    pub fn coverage(&self, status: Option<&FabricRunStatusSnapshot>) -> FabricCoverageReport {
        let observed: BTreeSet<i64> = self
            .fact_identities
            .iter()
            .map(|identity| identity.sequence)
            .collect();
        let gaps_truncated = observed
            .iter()
            .next_back()
            .and_then(|max| observed.iter().next().map(|min| (*max, *min)))
            .is_some_and(|(max, min)| max.saturating_sub(min) > 100_000);
        let gaps = if gaps_truncated {
            Vec::new()
        } else {
            sequence_gaps(&observed)
        };
        let mut per_origin: BTreeMap<String, u64> = BTreeMap::new();
        for identity in &self.fact_identities {
            *per_origin.entry(identity.origin_key.clone()).or_insert(0) += 1;
        }
        let last_page_complete = (self.pages_ingested > 0).then_some(self.complete);
        let mut reasons = Vec::new();
        if self.pages_ingested == 0 {
            reasons.push("no-pages-ingested".to_string());
        } else if !self.complete {
            reasons.push("last-page-incomplete".to_string());
        }
        if !gaps.is_empty() {
            reasons.push(format!("sequence-gaps:{}", gaps.len()));
        }
        if gaps_truncated {
            reasons.push("sequence-gaps:truncated-range".to_string());
        }
        let (status_observed, status_uncovered, status_ended, status_complete) = match status {
            Some(snapshot) => {
                if !snapshot.coverage.complete {
                    reasons.push("status-incomplete".to_string());
                }
                if snapshot.coverage.uncovered_through.is_some() {
                    reasons.push("status-uncovered-through".to_string());
                }
                (
                    Some(snapshot.coverage.observed_through),
                    snapshot.coverage.uncovered_through,
                    Some(snapshot.coverage.stream_ended),
                    Some(snapshot.coverage.complete),
                )
            }
            None => (None, None, None, None),
        };
        let complete = self.pages_ingested > 0
            && self.complete
            && gaps.is_empty()
            && !gaps_truncated
            && status_complete.unwrap_or(true)
            && status_uncovered.is_none();
        FabricCoverageReport {
            complete,
            partial: !complete,
            reasons,
            gaps,
            gaps_truncated,
            observed_from: observed.iter().next().copied(),
            observed_until: observed.iter().next_back().copied(),
            observed_sequences: observed.into_iter().collect(),
            per_origin,
            duplicates_skipped: self.duplicates_skipped,
            last_page_complete,
            status_observed_through: status_observed,
            status_uncovered_through: status_uncovered,
            status_stream_ended: status_ended,
            status_complete,
        }
    }
}

/// Outcome of ingesting one page into the ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FabricPageIngestReport {
    /// Fact identities newly recorded by this page.
    pub new_identities: Vec<FabricFactIdentity>,
    /// Facts skipped as `(origin, sequence)` duplicates.
    pub duplicate_count: u64,
    /// Coverage after ingestion.
    pub coverage: FabricCoverageReport,
}

/// Custody availability verdict for one declared publication
/// (AC4). `ReportPublished` alone never reaches `CustodySealed`:
/// that verdict additionally requires a real custody capability
/// (`ReadCustody` snapshot) sealing every declared member.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FabricAvailability {
    /// Published with bundle; every member sealed in custody.
    CustodySealed,
    /// Published with bundle; custody does not seal (all) members.
    CustodyMissing,
    /// Published with bundle; no custody capability was consulted.
    DeclaredUnverified,
    /// Step declared published but named no bundle.
    DeclaredWithoutBundle,
    /// Step skipped publication; its reason is preserved.
    NotPublished,
    /// Step failed to publish; its reason is preserved.
    PublicationFailed,
    /// No outcome was stated.
    UnspecifiedOutcome,
}

impl FabricAvailability {
    /// Canonical wire name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CustodySealed => "custody-sealed",
            Self::CustodyMissing => "custody-missing",
            Self::DeclaredUnverified => "declared-unverified",
            Self::DeclaredWithoutBundle => "declared-without-bundle",
            Self::NotPublished => "not-published",
            Self::PublicationFailed => "publication-failed",
            Self::UnspecifiedOutcome => "unspecified-outcome",
        }
    }
}

/// One bundle member as a declared reference: typed sha256 and
/// capture identities preserved, custody match stated separately
/// (`None` = not checked against any custody capability).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricMemberRef {
    /// Bundle-relative path as declared.
    pub rel_path: String,
    /// Typed member digest identity.
    pub sha256: FabricIdentity,
    /// Declared size in bytes.
    pub size_bytes: i64,
    /// Typed capture identity, when the capture stated one.
    pub capture_id: Option<FabricIdentity>,
    /// Whether custody seals this digest; `None` when unchecked.
    pub custody_matched: Option<bool>,
}

/// A `ReportPublished` fact converted to a declared reference
/// (AC4): state, revision context, members and custody
/// limitations preserved; `accredits_criterion` is structurally
/// false — a declared publication is never criterion compliance,
/// and availability is a custody statement, not a judgement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricPublicationRef {
    /// Fact position identity this reference was declared by.
    pub fact_identity: FabricFactIdentity,
    /// Producer identity text, when the fact names one.
    pub producer_run_id: Option<String>,
    /// Report name as declared.
    pub name: String,
    /// Declared outcome.
    pub outcome: FabricReportOutcome,
    /// Stage that ran the step, when stated.
    pub stage_id: Option<String>,
    /// Producer's reason text, when stated.
    pub reason: Option<String>,
    /// Typed publication identity; `None` when no bundle was named.
    pub publication_id: Option<FabricIdentity>,
    /// Bundle format as declared.
    pub bundle_format: Option<String>,
    /// Entry points as declared.
    pub entry_points: Vec<String>,
    /// Member references as declared.
    pub members: Vec<FabricMemberRef>,
    /// Custody availability verdict.
    pub availability: FabricAvailability,
    /// Custody/revision limitations stated as edges, never hidden.
    pub limitations: Vec<String>,
    /// Always false: a declared publication accredits nothing.
    pub accredits_criterion: bool,
}

fn declared_members(
    bundle: &FabricReportBundle,
    custody: Option<&FabricCustodySnapshot>,
) -> Result<Vec<FabricMemberRef>, FabricError> {
    bundle
        .members
        .iter()
        .map(|member| {
            Ok(FabricMemberRef {
                rel_path: member.rel_path.clone(),
                sha256: FabricIdentity::sha256(&member.sha256)?,
                size_bytes: member.size_bytes,
                capture_id: member
                    .capture_id
                    .as_deref()
                    .map(FabricIdentity::capture_id)
                    .transpose()?,
                custody_matched: custody.map(|snapshot| snapshot.seals_digest(&member.sha256)),
            })
        })
        .collect()
}

/// Converts one `report_published` fact into a declared reference,
/// assessed against an optional custody snapshot. Without a
/// custody capability the verdict stays `DeclaredUnverified` with
/// the limitation stated; bytes are never consulted to list this.
pub fn assess_publication(
    fact: &FabricProjectionFact,
    custody: Option<&FabricCustodySnapshot>,
) -> Result<FabricPublicationRef, FabricError> {
    fact.validate()?;
    let report = fact
        .report_published
        .as_ref()
        .ok_or_else(|| invalid("report_published"))?;
    let mut limitations = vec!["report-published-declares-not-proves".to_string()];
    let (publication_id, bundle_format, entry_points, members, availability) = match report.outcome
    {
        FabricReportOutcome::Skipped => {
            limitations.push("outcome-skipped".to_string());
            (
                None,
                None,
                Vec::new(),
                Vec::new(),
                FabricAvailability::NotPublished,
            )
        }
        FabricReportOutcome::Failed => {
            limitations.push("outcome-failed".to_string());
            (
                report.bundle.as_ref().and_then(|bundle| {
                    FabricIdentity::publication_id(bundle.publication_id.clone()).ok()
                }),
                report.bundle.as_ref().map(|bundle| bundle.format.clone()),
                report
                    .bundle
                    .as_ref()
                    .map_or_else(Vec::new, |bundle| bundle.entry_points.clone()),
                report
                    .bundle
                    .as_ref()
                    .map(|bundle| declared_members(bundle, custody))
                    .transpose()?
                    .unwrap_or_default(),
                FabricAvailability::PublicationFailed,
            )
        }
        FabricReportOutcome::Unspecified => {
            limitations.push("outcome-unspecified".to_string());
            (
                None,
                None,
                Vec::new(),
                Vec::new(),
                FabricAvailability::UnspecifiedOutcome,
            )
        }
        FabricReportOutcome::Published => match &report.bundle {
            None => {
                limitations.push("published-without-bundle".to_string());
                (
                    None,
                    None,
                    Vec::new(),
                    Vec::new(),
                    FabricAvailability::DeclaredWithoutBundle,
                )
            }
            Some(bundle) => {
                let publication = FabricIdentity::publication_id(&bundle.publication_id)?;
                let declared = declared_members(bundle, custody)?;
                let availability = match custody {
                    None => {
                        limitations.push("no-custody-capability-consulted".to_string());
                        FabricAvailability::DeclaredUnverified
                    }
                    Some(snapshot) => {
                        if snapshot.expired {
                            limitations.push("custody-expired".to_string());
                        }
                        if snapshot.takes_more {
                            limitations.push("custody-takes-more".to_string());
                        }
                        let missing: Vec<&str> = declared
                            .iter()
                            .filter(|member| !snapshot.seals_digest(&member.sha256.value))
                            .map(|member| member.rel_path.as_str())
                            .collect();
                        if snapshot.expired {
                            FabricAvailability::CustodyMissing
                        } else if missing.is_empty() {
                            FabricAvailability::CustodySealed
                        } else {
                            limitations
                                .push(format!("custody-missing-members:{}", missing.join(",")));
                            FabricAvailability::CustodyMissing
                        }
                    }
                };
                (
                    Some(publication),
                    Some(bundle.format.clone()),
                    bundle.entry_points.clone(),
                    declared,
                    availability,
                )
            }
        },
    };
    Ok(FabricPublicationRef {
        fact_identity: fact.envelope.identity(),
        producer_run_id: fact.envelope.origin.producer_run_id().map(str::to_string),
        name: report.name.clone(),
        outcome: report.outcome,
        stage_id: report.stage_id.clone(),
        reason: report.reason.clone(),
        publication_id,
        bundle_format,
        entry_points,
        members,
        availability,
        limitations,
        accredits_criterion: false,
    })
}

impl FabricPublicationRef {
    /// The AG-03 evidence record this declared reference supports:
    /// a support record of `declared` knowledge, not-run here,
    /// imported from the Fabric run. It can never derive to
    /// `verified` from the declaration alone, custody verdict
    /// included (AC4).
    #[must_use]
    pub fn to_evidence_record(
        &self,
        fabric_run_id: &str,
        task_id: &str,
        source_id: Option<String>,
        task_revision: Option<String>,
        criterion_hash: &str,
        criterion_text: &str,
        recorded_at: i64,
    ) -> EvidenceRecord {
        let publication_text = self.publication_id.as_ref().map_or_else(
            || format!("seq-{}", self.fact_identity.sequence),
            |identity| identity.value.clone(),
        );
        let seed = format!(
            "{}|{}|{}",
            self.fact_identity.stable_key(),
            self.name,
            publication_text
        );
        EvidenceRecord {
            version: crate::evidence::EVIDENCE_SCHEMA_VERSION,
            id: format!("fabric-pub-{}", &sha256_hex(seed.as_bytes())[..24]),
            kind: RecordKind::Support,
            task_id: task_id.to_string(),
            source_id,
            task_revision,
            criterion_hash: criterion_hash.to_string(),
            criterion_text: criterion_text.to_string(),
            criterion_index: None,
            code_revision: None,
            producer: format!("fabric-run:{fabric_run_id}"),
            method: "fabric-control/ObserveRun:ReportPublished".to_string(),
            knowledge_class: KnowledgeClass::Declared,
            result: Some(ExecutionResult::NotRun),
            verdict: None,
            command: None,
            exit_code: None,
            artifacts: vec![format!(
                "fabric-run:{fabric_run_id}/publication:{publication_text}"
            )],
            references: vec![self.fact_identity.stable_key()],
            scope: None,
            policy: None,
            target_status: None,
            acceptor: None,
            canonical_receipt: None,
            origin: RecordOrigin::Imported {
                from_source: Some(format!("fabric-run:{fabric_run_id}")),
            },
            recorded_at,
            note: Some(format!(
                "availability={} outcome={}",
                self.availability.as_str(),
                self.outcome.as_str()
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claims::{PRINCIPAL_LOCAL, PROVIDER_COMPATIBLE_FILE};
    use crate::evidence::{derive_support_state, ArtifactState, SupportDerivedState};
    use crate::execution::{CriterionBinding, ExecutionLimits};
    use crate::extension::TaskIdentity;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn principal(subject: &str) -> VerifiedPrincipal {
        VerifiedPrincipal {
            subject: subject.to_string(),
            kind: PRINCIPAL_LOCAL.to_string(),
            account: None,
        }
    }

    fn sample_request(route: ExecutionRoute) -> ExecutionRequest {
        let text = "Criterion holds";
        ExecutionRequest {
            schema_version: crate::execution::EXECUTION_SCHEMA_VERSION.to_string(),
            request_id: "exec-1".to_string(),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            identity: TaskIdentity {
                account: "local".to_string(),
                source_id: "src-1".to_string(),
                task_id: "TASK-1".to_string(),
                incarnation: None,
            },
            task_revision: SHA_A.to_string(),
            criterion: CriterionBinding {
                criterion_hash: criterion_identity(text),
                criterion_text: text.to_string(),
                criterion_index: Some(1),
            },
            requester: principal("alice"),
            effective_actor: principal("alice"),
            delegation: None,
            route,
            destination: "dest".to_string(),
            limits: ExecutionLimits {
                max_deliveries: 3,
                deadline_unix: 1_900_000_100,
            },
            work_order_ref: (route == ExecutionRoute::Factory)
                .then(|| WorkOrderRef::factory("wo-1")),
            context_capsule_id: None,
            issued_at_unix: 1_900_000_000,
        }
    }

    fn fact(run: &str, sequence: i64, origin: FabricFactOrigin) -> FabricProjectionFact {
        FabricProjectionFact {
            envelope: FabricFactEnvelope {
                run_id: run.to_string(),
                sequence,
                observed_at_unix: Some(1_900_000_000),
                caused_by: None,
                origin,
            },
            fact_kind: "run_phase_changed".to_string(),
            report_published: None,
            external_refs: Vec::new(),
        }
    }

    fn report_fact(
        outcome: FabricReportOutcome,
        bundle: Option<FabricReportBundle>,
    ) -> FabricProjectionFact {
        let mut fact = fact(
            "run-1",
            5,
            FabricFactOrigin::FromProducer {
                producer_run_id: "prod-1".to_string(),
            },
        );
        fact.fact_kind = "report_published".to_string();
        fact.report_published = Some(FabricReportPublished {
            name: "summary".to_string(),
            outcome,
            stage_id: Some("stage-1".to_string()),
            reason: None,
            bundle,
        });
        fact
    }

    fn bundle() -> FabricReportBundle {
        FabricReportBundle {
            publication_id: "pub-1".to_string(),
            format: "html".to_string(),
            entry_points: vec!["index.html".to_string()],
            members: vec![
                FabricReportMember {
                    rel_path: "index.html".to_string(),
                    sha256: SHA_A.to_string(),
                    size_bytes: 10,
                    capture_id: Some("cap-1".to_string()),
                },
                FabricReportMember {
                    rel_path: "data.json".to_string(),
                    sha256: SHA_B.to_string(),
                    size_bytes: 20,
                    capture_id: None,
                },
            ],
        }
    }

    #[test]
    fn same_text_in_different_identity_slots_never_collapses() {
        let shared = "shared-text";
        let identities = [
            FabricIdentity::command_id(shared).expect("command"),
            FabricIdentity::fabric_run_id(shared).expect("run"),
            FabricIdentity::producer_run_id(shared).expect("producer"),
            FabricIdentity::publication_id(shared).expect("publication"),
            FabricIdentity::capture_id(shared).expect("capture"),
        ];
        let keys: BTreeSet<String> = identities.iter().map(FabricIdentity::stable_key).collect();
        assert_eq!(keys.len(), 5);
        let digest = FabricIdentity::sha256(SHA_A).expect("digest");
        assert_ne!(
            digest.stable_key(),
            FabricIdentity::capture_id(SHA_A).expect("cap").stable_key()
        );
        // Digest hygiene: bare lowercase hex only.
        assert!(FabricIdentity::sha256("sha256:abc").is_err());
        assert!(FabricIdentity::sha256(&SHA_A.to_uppercase()).is_err());
        assert!(FabricIdentity::sha256("xyz").is_err());
        // Origin keys: a producer id equal to the run id still keys
        // apart from both Fabric-side origins.
        let from_producer = FabricFactOrigin::FromProducer {
            producer_run_id: "run-1".to_string(),
        }
        .stable_key("run-1");
        let fabric_only = FabricFactOrigin::FabricOnly.stable_key("run-1");
        let unknown = FabricFactOrigin::Unknown.stable_key("run-1");
        assert_ne!(from_producer, fabric_only);
        assert_ne!(from_producer, unknown);
        assert_ne!(fabric_only, unknown);
    }

    #[test]
    fn missing_origin_decodes_as_unknown_not_fabric_only() {
        let fact: FabricProjectionFact = serde_json::from_value(serde_json::json!({
            "envelope": {"run_id": "run-1", "sequence": 1},
            "fact_kind": "run_registered"
        }))
        .expect("decode");
        assert_eq!(fact.envelope.origin, FabricFactOrigin::Unknown);
        assert_ne!(
            fact.envelope.origin.stable_key("run-1"),
            FabricFactOrigin::FabricOnly.stable_key("run-1")
        );
    }

    #[test]
    fn start_request_carries_only_real_proto_fields() {
        let mapping =
            FabricMapping::for_request(&sample_request(ExecutionRoute::ExternalRunner), "src");
        let auth = FabricStartAuthorization {
            endpoint_configured: true,
            authorized: true,
        };
        let built = build_start_run_request(
            &mapping,
            &auth,
            FabricStartSpec {
                pipeline_key: "pipe-1".to_string(),
                display_name: "Run".to_string(),
                parameters: vec![FabricRunParameter {
                    name: "mode".to_string(),
                    value: FabricParameterValue::Text {
                        value: "fast".to_string(),
                    },
                }],
                job_id: None,
                reexecution: FabricReexecution::NotTolerated,
            },
        )
        .expect("start builds");
        let value = serde_json::to_value(&built).expect("json");
        let keys: BTreeSet<&str> = value
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            BTreeSet::from([
                "command_id",
                "correlation",
                "display_name",
                "parameters",
                "pipeline_key",
                "reexecution"
            ])
        );
        assert!(!value
            .as_object()
            .expect("object")
            .contains_key("external_refs"));
        assert_eq!(built.command_id, mapping.command_id);
        assert_eq!(
            built.correlation.as_deref(),
            Some(mapping.correlation.as_str())
        );
        assert_eq!(built.rpc_name(), "StartRun");
        // No ListReports-shaped surface anywhere on the start type:
        // publications arrive only as ObserveRun facts (AC3).
        let text = serde_json::to_string(&built).expect("text");
        assert!(!text.contains("external_refs"));
        assert!(!text.contains("list_reports"));
    }

    #[test]
    fn start_guards_factory_route_endpoint_and_authorization() {
        let spec = FabricStartSpec {
            pipeline_key: "pipe-1".to_string(),
            display_name: "Run".to_string(),
            parameters: Vec::new(),
            job_id: None,
            reexecution: FabricReexecution::Tolerated,
        };
        let allowed = FabricStartAuthorization {
            endpoint_configured: true,
            authorized: true,
        };
        // Factory route (with a WorkOrderRef): never re-started.
        let factory = FabricMapping::for_request(&sample_request(ExecutionRoute::Factory), "src");
        assert_eq!(
            build_start_run_request(&factory, &allowed, spec.clone()),
            Err(FabricError::FactoryRouteForbidden)
        );
        // External route without endpoint, then without authorization.
        let external =
            FabricMapping::for_request(&sample_request(ExecutionRoute::ExternalRunner), "src");
        assert_eq!(
            build_start_run_request(
                &external,
                &FabricStartAuthorization {
                    endpoint_configured: false,
                    authorized: true,
                },
                spec.clone()
            ),
            Err(FabricError::NoEndpointConfigured)
        );
        assert_eq!(
            build_start_run_request(
                &external,
                &FabricStartAuthorization {
                    endpoint_configured: true,
                    authorized: false,
                },
                spec.clone()
            ),
            Err(FabricError::StartNotAuthorized)
        );
        let tolerated = build_start_run_request(&external, &allowed, spec).expect("builds");
        assert_eq!(tolerated.rpc_name(), "StartReexecutableRun");
        // Mapping preserves actor pieces as distinct references.
        let request = sample_request(ExecutionRoute::Factory);
        let mapped = FabricMapping::for_request(&request, "src");
        assert_eq!(mapped.requester, request.requester);
        assert_eq!(mapped.effective_actor, request.effective_actor);
        assert_eq!(mapped.work_order_ref, request.work_order_ref);
        assert_eq!(mapped.identity, request.identity);
        assert_ne!(mapped.command_id, mapped.correlation);
    }

    #[test]
    fn cursor_deduplicates_by_origin_and_sequence_and_shows_gaps() {
        let from_producer = FabricFactOrigin::FromProducer {
            producer_run_id: "prod-1".to_string(),
        };
        let page1 = FabricFactPage {
            run_id: "run-1".to_string(),
            facts: vec![
                fact("run-1", 2, from_producer.clone()),
                fact("run-1", 1, FabricFactOrigin::FabricOnly),
                fact("run-1", 1, from_producer.clone()),
            ],
            next_page_token: Some("tok-1".to_string()),
            complete: false,
            version: 1,
        };
        let mut ledger = FabricCursorLedger::new("exec-1");
        let first = ledger.ingest_page(&page1, Some("run-1")).expect("ingest");
        assert_eq!(first.new_identities.len(), 3);
        assert_eq!(first.duplicate_count, 0);
        // Same sequence under another origin is another fact;
        // ranges 1..=2 show no gap yet, stream still partial.
        assert!(!first.coverage.complete);
        assert!(first.coverage.partial);
        // Re-delivery of the same page deduplicates everything.
        let replay = ledger.ingest_page(&page1, Some("run-1")).expect("replay");
        assert_eq!(replay.new_identities.len(), 0);
        assert_eq!(replay.duplicate_count, 3);
        assert_eq!(ledger.duplicates_skipped, 3);
        assert_eq!(ledger.fact_identities.len(), 3);
        // A later page jumps to 4: sequence 3 stays a visible gap.
        let page2 = FabricFactPage {
            run_id: "run-1".to_string(),
            facts: vec![fact("run-1", 4, FabricFactOrigin::FabricOnly)],
            next_page_token: None,
            complete: true,
            version: 1,
        };
        let third = ledger.ingest_page(&page2, Some("run-1")).expect("ingest2");
        assert_eq!(third.coverage.gaps, vec![3]);
        assert!(!third.coverage.complete);
        assert!(third.coverage.partial);
        assert!(third
            .coverage
            .reasons
            .iter()
            .any(|reason| reason.starts_with("sequence-gaps")));
        assert_eq!(ledger.next_page_token, None);
        // Foreign page refused whole: cursor does not move.
        let foreign = FabricFactPage {
            run_id: "run-2".to_string(),
            facts: vec![fact("run-2", 9, FabricFactOrigin::FabricOnly)],
            next_page_token: Some("tok-x".to_string()),
            complete: true,
            version: 1,
        };
        assert_eq!(
            ledger.ingest_page(&foreign, Some("run-1")),
            Err(FabricError::ForeignRun)
        );
        assert_eq!(ledger.fact_identities.len(), 4);
        assert_eq!(ledger.pages_ingested, 3);
    }

    #[test]
    fn publication_is_declared_until_custody_seals_it_and_never_accredits() {
        let fact = report_fact(FabricReportOutcome::Published, Some(bundle()));
        // No custody capability consulted: declared, unverified.
        let unchecked = assess_publication(&fact, None).expect("assess");
        assert_eq!(
            unchecked.availability,
            FabricAvailability::DeclaredUnverified
        );
        assert!(!unchecked.accredits_criterion);
        assert!(unchecked
            .limitations
            .iter()
            .any(|note| note == "no-custody-capability-consulted"));
        assert_eq!(unchecked.members.len(), 2);
        assert_eq!(unchecked.members[0].custody_matched, None);
        assert_eq!(unchecked.members[1].capture_id, None);
        // Typed member identities stay distinct from the publication id.
        assert_eq!(
            unchecked.publication_id.as_ref().expect("pub").stable_key(),
            "publication-id:pub-1"
        );
        assert_eq!(
            unchecked.members[0].sha256.stable_key(),
            format!("sha256:{SHA_A}")
        );
        assert_eq!(
            unchecked.members[0]
                .capture_id
                .as_ref()
                .expect("cap")
                .stable_key(),
            "capture-id:cap-1"
        );
        // AG-03 record: declared support, not-run here, never verified.
        let record = unchecked.to_evidence_record(
            "run-1",
            "TASK-1",
            Some("src-1".to_string()),
            Some(SHA_A.to_string()),
            &criterion_identity("Criterion holds"),
            "Criterion holds",
            1_900_000_000,
        );
        record.validate().expect("evidence valid");
        assert_eq!(record.knowledge_class, KnowledgeClass::Declared);
        let derived = derive_support_state(&record, true, |_| ArtifactState::Available);
        assert_ne!(derived, SupportDerivedState::Verified);
        assert!(!derived.fulfills());

        // Partial custody: only one member sealed (prefixed digest).
        let partial = FabricCustodySnapshot {
            sealed: vec![FabricCustodyObject {
                name: "index.html".to_string(),
                digest: format!("sha256:{SHA_A}"),
                size_bytes: 10,
                reference: None,
                stage_id: None,
            }],
            held: vec!["data.json".to_string()],
            takes_more: true,
            expired: false,
        };
        let assessed = assess_publication(&fact, Some(&partial)).expect("assess partial");
        assert_eq!(assessed.availability, FabricAvailability::CustodyMissing);
        assert_eq!(assessed.members[0].custody_matched, Some(true));
        assert_eq!(assessed.members[1].custody_matched, Some(false));
        assert!(assessed
            .limitations
            .iter()
            .any(|note| note.starts_with("custody-missing-members:data.json")));
        assert!(assessed
            .limitations
            .iter()
            .any(|note| note == "custody-takes-more"));

        // Full custody seals it as available custody — and still
        // accredits nothing by itself.
        let full = FabricCustodySnapshot {
            sealed: vec![
                FabricCustodyObject {
                    name: "index.html".to_string(),
                    digest: SHA_A.to_string(),
                    size_bytes: 10,
                    reference: None,
                    stage_id: None,
                },
                FabricCustodyObject {
                    name: "data.json".to_string(),
                    digest: format!("sha256:{SHA_B}"),
                    size_bytes: 20,
                    reference: None,
                    stage_id: None,
                },
            ],
            held: Vec::new(),
            takes_more: false,
            expired: false,
        };
        let sealed = assess_publication(&fact, Some(&full)).expect("assess full");
        assert_eq!(sealed.availability, FabricAvailability::CustodySealed);
        assert!(!sealed.accredits_criterion);
        let sealed_record = sealed.to_evidence_record(
            "run-1",
            "TASK-1",
            None,
            None,
            &criterion_identity("Criterion holds"),
            "Criterion holds",
            1_900_000_000,
        );
        let derived_sealed =
            derive_support_state(&sealed_record, true, |_| ArtifactState::Available);
        assert!(!derived_sealed.fulfills());
    }

    #[test]
    fn publication_partial_states_stay_visible() {
        let skipped = report_fact(FabricReportOutcome::Skipped, None);
        let assessed = assess_publication(&skipped, None).expect("skipped");
        assert_eq!(assessed.availability, FabricAvailability::NotPublished);
        assert_eq!(assessed.publication_id, None);
        assert!(assessed.members.is_empty());

        let no_bundle = report_fact(FabricReportOutcome::Published, None);
        let assessed = assess_publication(&no_bundle, None).expect("no bundle");
        assert_eq!(
            assessed.availability,
            FabricAvailability::DeclaredWithoutBundle
        );
        assert_eq!(assessed.publication_id, None);

        let expired_custody = FabricCustodySnapshot {
            sealed: vec![FabricCustodyObject {
                name: "index.html".to_string(),
                digest: SHA_A.to_string(),
                size_bytes: 10,
                reference: None,
                stage_id: None,
            }],
            held: Vec::new(),
            takes_more: false,
            expired: true,
        };
        let failed_fact = report_fact(FabricReportOutcome::Published, Some(bundle()));
        let assessed = assess_publication(&failed_fact, Some(&expired_custody)).expect("expired");
        assert_eq!(assessed.availability, FabricAvailability::CustodyMissing);
        assert!(assessed
            .limitations
            .iter()
            .any(|note| note == "custody-expired"));
        assert_eq!(assessed.members[0].custody_matched, Some(false));
    }

    #[test]
    fn publication_partial_and_repeated_traversal_is_equivalent() {
        // Partial traversal: one page carrying the report fact is
        // ingested, then the publication is assessed against a
        // custody snapshot that seals only one of its two members.
        let fact = report_fact(FabricReportOutcome::Published, Some(bundle()));
        let page = FabricFactPage {
            run_id: "run-1".to_string(),
            facts: vec![fact.clone()],
            next_page_token: Some("tok-1".to_string()),
            complete: false,
            version: 1,
        };
        let mut ledger = FabricCursorLedger::new("exec-1");
        let first_ingest = ledger.ingest_page(&page, Some("run-1")).expect("ingest");
        assert_eq!(first_ingest.new_identities.len(), 1);
        assert_eq!(first_ingest.duplicate_count, 0);
        assert!(!first_ingest.coverage.complete);
        assert!(first_ingest.coverage.partial);
        assert_eq!(ledger.next_page_token.as_deref(), Some("tok-1"));

        let partial_custody = FabricCustodySnapshot {
            sealed: vec![FabricCustodyObject {
                name: "index.html".to_string(),
                digest: format!("sha256:{SHA_A}"),
                size_bytes: 10,
                reference: None,
                stage_id: None,
            }],
            held: vec!["data.json".to_string()],
            takes_more: true,
            expired: false,
        };
        let assessed = assess_publication(&fact, Some(&partial_custody)).expect("assess");
        assert_eq!(assessed.availability, FabricAvailability::CustodyMissing);
        assert!(!assessed.accredits_criterion);
        assert_eq!(assessed.members.len(), 2);
        assert_eq!(assessed.members[0].custody_matched, Some(true));
        assert_eq!(assessed.members[1].custody_matched, Some(false));
        assert!(assessed
            .limitations
            .iter()
            .any(|note| note == "report-published-declares-not-proves"));
        assert!(assessed
            .limitations
            .iter()
            .any(|note| note == "custody-takes-more"));
        assert!(assessed
            .limitations
            .iter()
            .any(|note| note.starts_with("custody-missing-members:data.json")));
        assert_eq!(
            assessed.publication_id.as_ref().expect("pub").stable_key(),
            "publication-id:pub-1"
        );
        assert_eq!(assessed.fact_identity, fact.envelope.identity());

        let record = assessed.to_evidence_record(
            "run-1",
            "TASK-1",
            Some("src-1".to_string()),
            Some(SHA_A.to_string()),
            &criterion_identity("Criterion holds"),
            "Criterion holds",
            1_900_000_000,
        );
        record.validate().expect("evidence valid");
        assert_eq!(record.knowledge_class, KnowledgeClass::Declared);
        assert_eq!(record.result, Some(ExecutionResult::NotRun));
        let derived = derive_support_state(&record, true, |_| ArtifactState::Available);
        assert!(!derived.fulfills());

        // Repeated traversal: re-ingesting the same page and
        // re-assessing the same fact reproduce the same verdicts,
        // identities and evidence record instead of duplicating or
        // drifting.
        let replay = ledger.ingest_page(&page, Some("run-1")).expect("replay");
        assert_eq!(replay.new_identities.len(), 0);
        assert_eq!(replay.duplicate_count, 1);
        assert_eq!(ledger.fact_identities.len(), 1);
        assert_eq!(ledger.duplicates_skipped, 1);
        assert_eq!(replay.coverage.observed_sequences, vec![5]);
        assert_eq!(replay.coverage.per_origin, first_ingest.coverage.per_origin);
        assert_eq!(replay.coverage.gaps, first_ingest.coverage.gaps);
        assert_eq!(replay.coverage.complete, first_ingest.coverage.complete);

        let reassessed = assess_publication(&fact, Some(&partial_custody)).expect("assess again");
        assert_eq!(reassessed, assessed);
        let record_again = reassessed.to_evidence_record(
            "run-1",
            "TASK-1",
            Some("src-1".to_string()),
            Some(SHA_A.to_string()),
            &criterion_identity("Criterion holds"),
            "Criterion holds",
            1_900_000_000,
        );
        assert_eq!(record_again.id, record.id);
        assert_eq!(record_again.producer, record.producer);
        assert_eq!(record_again.artifacts, record.artifacts);
        assert_eq!(record_again.references, record.references);
        assert_eq!(record_again.note, record.note);

        // Partial states stay visible on repetition: a skipped
        // step and a published step without a bundle name no
        // publication and carry no members.
        let skipped = report_fact(FabricReportOutcome::Skipped, None);
        let skipped_assessed = assess_publication(&skipped, None).expect("skipped");
        assert_eq!(
            skipped_assessed.availability,
            FabricAvailability::NotPublished
        );
        assert_eq!(skipped_assessed.publication_id, None);
        assert!(skipped_assessed.members.is_empty());
        let skipped_again = assess_publication(&skipped, None).expect("skipped again");
        assert_eq!(skipped_again, skipped_assessed);

        let no_bundle = report_fact(FabricReportOutcome::Published, None);
        let no_bundle_assessed = assess_publication(&no_bundle, None).expect("no bundle");
        assert_eq!(
            no_bundle_assessed.availability,
            FabricAvailability::DeclaredWithoutBundle
        );
        assert_eq!(no_bundle_assessed.publication_id, None);
        assert!(no_bundle_assessed.members.is_empty());
    }
}
