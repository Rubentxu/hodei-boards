//! Fabric execution parameters (HDB-163): the `StartRun` request
//! shape, run parameters, start authorization and spec, and
//! Boards' persisted mapping; observed facts never enter here.

use serde::{Deserialize, Serialize};

use super::contract::{
    invalid, is_clean_token, is_optional_clean, FabricError, FABRIC_MAPPING_SCHEMA_VERSION,
    FABRIC_PROTO_REVISION, MAX_ID_LEN, MAX_TEXT_LEN,
};
use crate::evidence::{criterion_identity, is_sha256_hex, sha256_hex};
use crate::execution::{ExecutionRequest, ExecutionRoute, WorkOrderRef};
use crate::extension::TaskIdentity;
use crate::{DelegationGrant, VerifiedPrincipal};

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

    pub(super) fn validate(&self) -> Result<(), FabricError> {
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
