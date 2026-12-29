//! Fabric wire contract primitives (HDB-163): pinned proto
//! constants, token hygiene, typed identities, the fact envelope
//! and external references shared by the execution-parameter and
//! observation surfaces; no start, observation or publication
//! rule lives here.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::evidence::is_sha256_hex;

/// Pinned Fabric control proto revision these DTOs mirror.
pub const FABRIC_PROTO_REVISION: &str = "7f9da6bf505add115a3eb386b913135f66fbea59";

/// Pinned proto path inside the Fabric repository.
pub const FABRIC_PROTO_PATH: &str =
    "adapters/control-api/proto/src/main/proto/fabric_control.proto";

/// Schema identifier of Boards' own Fabric mapping DTO.
pub const FABRIC_MAPPING_SCHEMA_VERSION: &str = "hodei-boards/fabric-mapping@1";

/// Runtime label recorded for Fabric-owned runs.
pub const FABRIC_RUNTIME: &str = "pipelinek-fabric";

pub(super) const MAX_ID_LEN: usize = 512;
pub(super) const MAX_TEXT_LEN: usize = 2048;

pub(super) fn is_clean_token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
        && value.trim() == value
}

pub(super) fn is_optional_clean(value: &Option<String>, max: usize) -> bool {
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

pub(super) fn invalid(field: &'static str) -> FabricError {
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
/// Decoding delegates to the same `build` validation as the
/// constructors, so a malformed digest or an empty publication
/// id is rejected on both paths.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricIdentity {
    /// Which identity vocabulary the value belongs to.
    pub kind: FabricIdentityKind,
    /// The provider's own text for that identity.
    pub value: String,
}

impl<'de> Deserialize<'de> for FabricIdentity {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Wire {
            kind: FabricIdentityKind,
            value: String,
        }
        let wire = Wire::deserialize(deserializer)?;
        Self::build(wire.kind, wire.value)
            .map_err(|error| <D::Error as serde::de::Error>::custom(error.to_string()))
    }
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

    pub(super) fn validate(&self) -> Result<(), FabricError> {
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
