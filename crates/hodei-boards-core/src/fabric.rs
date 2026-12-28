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

//! # Layering (HDB-163)
//!
//! - `contract` — pinned proto constants, token hygiene, the
//!   typed identities, the fact envelope and the error type
//!   shared by both surfaces.
//! - `parameters` — execution parameters: the `StartRun`
//!   request shape, run parameters, start authorization and
//!   spec, and Boards' persisted mapping.
//! - `observation` — observed facts: fact pages, refusals,
//!   run-status and custody snapshots, and the cursor ledger.
//! - `publication` — publication assessment: availability
//!   verdicts, declared references and the evidence conversion.
//!
//! This facade re-exports every public item at its original
//! `fabric::` path and keeps the start coordination
//! ([`build_start_run_request`]): mapping validation, the route,
//! endpoint and authorization guards run here, in that order, so
//! the parameter and observation surfaces stay independent.

mod contract;
mod observation;
mod parameters;
mod publication;

pub use contract::{
    FabricError, FabricExternalRef, FabricFactCausation, FabricFactEnvelope, FabricFactIdentity,
    FabricFactOrigin, FabricIdentity, FabricIdentityKind, FABRIC_MAPPING_SCHEMA_VERSION,
    FABRIC_PROTO_PATH, FABRIC_PROTO_REVISION, FABRIC_RUNTIME,
};
pub use observation::{
    sequence_gaps, FabricCoverageReport, FabricCursorLedger, FabricCustodyObject,
    FabricCustodySnapshot, FabricFactPage, FabricFactReadRefusal, FabricObserveReply,
    FabricPageIngestReport, FabricProjectionFact, FabricReportBundle, FabricReportMember,
    FabricReportOutcome, FabricReportPublished, FabricRunStatusReply, FabricRunStatusSnapshot,
    FabricStatusCoverage,
};
pub use parameters::{
    FabricCommandReply, FabricMapping, FabricParameterValue, FabricReexecution, FabricRejection,
    FabricRunParameter, FabricStartAuthorization, FabricStartRunRequest, FabricStartSpec,
};
pub use publication::{
    assess_publication, FabricAvailability, FabricMemberRef, FabricPublicationRef,
};

use crate::execution::ExecutionRoute;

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

#[cfg(test)]
mod tests;
