//! Real gRPC wire transport for the Fabric control adapter
//! (HDB-38 / INT-02, AC5).
//!
//! Implements the [`crate::fabric_adapter::FabricDriver`] seam over HTTP/2 against a
//! live Fabric northbound endpoint, using a tonic client
//! generated at build time from the vendored pinned proto
//! (`proto/fabric_control.proto`, byte-identical to Fabric
//! revision `FABRIC_PROTO_REVISION`, sha256
//! `812949e01e66c2c3b444bc386b926eb74a8bd3aa5e41eda7d531055c6f587b56`).
//! The whole module sits behind the `fabric-wire` feature: the
//! default build ships no wire client and keeps reporting an
//! honest not-run when only an endpoint is configured.
//!
//! The proto's own rule is preserved end to end: a refusal is a
//! body (`Rejection`, `FactReadRefused`, `RunStatusRefused`), a
//! failure is a transport status. Body refusals decode into the
//! typed core DTOs; a tonic `Status` becomes
//! [`FabricServiceError::Transport`] and never dresses itself as
//! a domain refusal. The guards live in the service layer and
//! are not relaxed here: this driver only dials when the caller
//! already built a start request through them (AC6).
//!
//! Plaintext HTTP/2 is the transport of the loopback profile
//! (`ServerBinding.LoopbackPlaintext` on the Fabric side). The
//! endpoint is an operator-configured `host:port` or
//! `http(s)://host:port` from `HODEI_BOARDS_FABRIC_ENDPOINT`;
//! no credential travels in this build, which is exactly the
//! profile that binding admits.

use std::str::FromStr;
use std::time::Duration;

use async_trait::async_trait;
use hodei_boards_core::{
    FabricCommandReply, FabricCustodyObject, FabricCustodySnapshot, FabricExternalRef,
    FabricFactCausation, FabricFactEnvelope, FabricFactOrigin, FabricFactPage,
    FabricFactReadRefusal, FabricObserveReply, FabricParameterValue, FabricProjectionFact,
    FabricReexecution, FabricRejection, FabricReportBundle, FabricReportMember,
    FabricReportOutcome, FabricReportPublished, FabricRunParameter, FabricRunStatusReply,
    FabricRunStatusSnapshot, FabricStartRunRequest, FabricStatusCoverage,
};
use tonic::transport::{Channel, Endpoint};

use crate::fabric_adapter::{FabricDriver, FabricServiceError};

mod pb {
    tonic::include_proto!("pipelinek.fabric.control.v1");
}

use pb::fabric_control_client::FabricControlClient;

/// Per-call deadline on the channel. The server applies its
/// own request timeout on top; this only bounds how long
/// Boards waits for an answer that never comes.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Wire driver over a tonic [`Channel`]. Construction is lazy:
/// no socket is opened until the first call, so building the
/// driver neither proves nor claims reachability.
pub struct WireFabricDriver {
    client: FabricControlClient<Channel>,
    endpoint: String,
}

impl WireFabricDriver {
    /// Builds the driver for `endpoint`, accepting either
    /// `host:port` (plaintext loopback profile) or a full
    /// `http://`/`https://` URL. An empty endpoint is refused
    /// here rather than dialing a default nobody chose.
    pub fn connect_lazy(endpoint: &str) -> Result<Self, FabricServiceError> {
        let endpoint = endpoint.trim();
        if endpoint.is_empty() {
            return Err(FabricServiceError::Transport(
                "fabric endpoint configured but empty (not-run)".to_string(),
            ));
        }
        let normalized = if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
            endpoint.to_string()
        } else {
            format!("http://{endpoint}")
        };
        let channel = Endpoint::from_str(&normalized)
            .map_err(|_| {
                FabricServiceError::Transport("fabric endpoint is not a valid URI".to_string())
            })?
            .timeout(REQUEST_TIMEOUT)
            .connect_lazy();
        Ok(Self {
            client: FabricControlClient::new(channel),
            endpoint: normalized,
        })
    }

    /// Normalized endpoint this driver dials.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

fn transport<T>(
    rpc: &str,
    reply: Result<tonic::Response<T>, tonic::Status>,
) -> Result<T, FabricServiceError> {
    reply
        .map(tonic::Response::into_inner)
        .map_err(|status| FabricServiceError::Transport(format!("{rpc}: {status}")))
}

#[async_trait]
impl FabricDriver for WireFabricDriver {
    async fn start_run(
        &self,
        request: &FabricStartRunRequest,
    ) -> Result<FabricCommandReply, FabricServiceError> {
        let mut client = self.client.clone();
        let reply = client
            .start_run(tonic::Request::new(start_request_to_proto(request)))
            .await;
        Ok(command_reply_from_proto(transport("StartRun", reply)?))
    }

    async fn start_reexecutable_run(
        &self,
        request: &FabricStartRunRequest,
    ) -> Result<FabricCommandReply, FabricServiceError> {
        let mut client = self.client.clone();
        let reply = client
            .start_reexecutable_run(tonic::Request::new(start_request_to_proto(request)))
            .await;
        Ok(command_reply_from_proto(transport(
            "StartReexecutableRun",
            reply,
        )?))
    }

    async fn observe_run(
        &self,
        run_id: &str,
        after_page_token: Option<&str>,
        limit: i32,
    ) -> Result<FabricObserveReply, FabricServiceError> {
        let mut client = self.client.clone();
        let reply = client
            .observe_run(tonic::Request::new(pb::ObserveRunRequest {
                run_id: run_id.to_string(),
                after_page_token: after_page_token.map(str::to_string),
                limit,
            }))
            .await;
        observe_reply_from_proto(transport("ObserveRun", reply)?)
    }

    async fn get_run_status(
        &self,
        run_id: &str,
        if_revision: Option<&str>,
    ) -> Result<FabricRunStatusReply, FabricServiceError> {
        let mut client = self.client.clone();
        let reply = client
            .get_run_status(tonic::Request::new(pb::GetRunStatusRequest {
                run_id: run_id.to_string(),
                if_revision: if_revision.map(str::to_string),
            }))
            .await;
        Ok(status_reply_from_proto(transport("GetRunStatus", reply)?))
    }

    async fn read_custody(
        &self,
        run_id: &str,
    ) -> Result<Option<FabricCustodySnapshot>, FabricServiceError> {
        let mut client = self.client.clone();
        let reply = client
            .read_custody(tonic::Request::new(pb::ReadCustodyRequest {
                run_id: run_id.to_string(),
            }))
            .await;
        let reply = transport("ReadCustody", reply)?;
        // An absent snapshot is the server saying this deployment
        // holds no custody capability to consult (driver contract:
        // `Ok(None)`), never an invented empty snapshot.
        Ok(reply.snapshot.map(custody_from_proto))
    }
}

/// Core start request to the wire message, field for field as
/// the pinned proto declares them (1..7). No `external_refs`
/// exists on this message and none is invented (AC3).
fn start_request_to_proto(request: &FabricStartRunRequest) -> pb::StartRunRequest {
    pb::StartRunRequest {
        pipeline_key: request.pipeline_key.clone(),
        display_name: request.display_name.clone(),
        parameters: request.parameters.iter().map(parameter_to_proto).collect(),
        correlation: request.correlation.clone(),
        command_id: request.command_id.clone(),
        job_id: request.job_id.clone(),
        reexecution: i32::from(match request.reexecution {
            FabricReexecution::NotTolerated => pb::Reexecution::NotTolerated,
            FabricReexecution::Tolerated => pb::Reexecution::Tolerated,
        }),
    }
}

fn parameter_to_proto(parameter: &FabricRunParameter) -> pb::RunParameter {
    let value = match &parameter.value {
        FabricParameterValue::Text { value } => pb::run_parameter::Value::Text(pb::TextParameter {
            value: value.clone(),
        }),
        FabricParameterValue::Choice { value, choices } => {
            pb::run_parameter::Value::Choice(pb::ChoiceParameter {
                value: value.clone(),
                choices: choices.clone(),
            })
        }
        FabricParameterValue::Flag { enabled } => {
            pb::run_parameter::Value::Flag(pb::FlagParameter { enabled: *enabled })
        }
        FabricParameterValue::Credential { secret_ref } => {
            pb::run_parameter::Value::Credential(pb::CredentialParameter {
                secret_ref: secret_ref.clone(),
            })
        }
    };
    pb::RunParameter {
        name: parameter.name.clone(),
        value: Some(value),
    }
}

/// `CommandReply` body to the core reply: accepted run id, or
/// the typed `Rejection` with its arm name as the kind
/// (`not-found`/`conflict`/`not-permitted`/`unsupported-version`).
fn command_reply_from_proto(reply: pb::CommandReply) -> FabricCommandReply {
    use pb::command_reply::Result;
    match reply.result {
        Some(Result::AcceptedRunId(run_id)) => FabricCommandReply::Accepted(run_id),
        Some(Result::Rejected(rejection)) => {
            FabricCommandReply::Rejected(rejection_from_proto(rejection))
        }
        None => FabricCommandReply::Rejected(FabricRejection {
            kind: "unspecified".to_string(),
            id: None,
            detail: None,
        }),
    }
}

fn rejection_from_proto(rejection: pb::Rejection) -> FabricRejection {
    use pb::rejection::Reason;
    match rejection.reason {
        Some(Reason::NotFound(not_found)) => FabricRejection {
            kind: "not-found".to_string(),
            id: Some(not_found.id),
            detail: None,
        },
        Some(Reason::Conflict(conflict)) => FabricRejection {
            kind: "conflict".to_string(),
            id: Some(conflict.id),
            detail: Some(conflict.detail),
        },
        Some(Reason::NotPermitted(not_permitted)) => FabricRejection {
            kind: "not-permitted".to_string(),
            id: None,
            detail: Some(not_permitted.detail),
        },
        Some(Reason::UnsupportedVersion(version)) => FabricRejection {
            kind: "unsupported-version".to_string(),
            id: None,
            detail: Some(format!(
                "found {} supported {}",
                version.found, version.supported
            )),
        },
        None => FabricRejection {
            kind: "unspecified".to_string(),
            id: None,
            detail: None,
        },
    }
}

/// `ObserveRunReply` body to the core reply. An unset oneof is
/// off-contract wire data, reported as a transport failure
/// rather than dressed as a page or a refusal.
fn observe_reply_from_proto(
    reply: pb::ObserveRunReply,
) -> Result<FabricObserveReply, FabricServiceError> {
    use pb::observe_run_reply::Result;
    match reply.result {
        Some(Result::Page(page)) => Ok(FabricObserveReply::Page(page_from_proto(page))),
        Some(Result::Refused(refused)) => {
            Ok(FabricObserveReply::Refused(refusal_from_proto(refused)))
        }
        None => Err(FabricServiceError::Transport(
            "ObserveRun: reply carried no result arm".to_string(),
        )),
    }
}

fn page_from_proto(page: pb::FactPage) -> FabricFactPage {
    FabricFactPage {
        run_id: page.run_id,
        facts: page.facts.into_iter().map(fact_from_proto).collect(),
        next_page_token: page.next_page_token,
        complete: page.complete,
        version: page.version,
    }
}

fn refusal_from_proto(refused: pb::FactReadRefused) -> FabricFactReadRefusal {
    use pb::fact_read_refused::Reason;
    match refused.reason {
        Some(Reason::UnknownRun(unknown)) => FabricFactReadRefusal::UnknownRun {
            run_id: unknown.run_id,
        },
        Some(Reason::CursorBeforeStart(cursor)) => FabricFactReadRefusal::CursorBeforeStart {
            after_sequence: cursor.after_sequence,
            first_sequence: cursor.first_sequence,
        },
        Some(Reason::NonPositiveLimit(limit)) => {
            FabricFactReadRefusal::NonPositiveLimit { limit: limit.limit }
        }
        Some(Reason::UnmappedEvent(event)) => FabricFactReadRefusal::UnmappedEvent {
            run_id: event.run_id,
            after_sequence: event.after_sequence,
            kind: event.kind,
        },
        Some(Reason::EventVersionTooNew(event)) => FabricFactReadRefusal::EventVersionTooNew {
            run_id: event.run_id,
            after_sequence: event.after_sequence,
            event_version: event.event_version,
            kind: event.kind,
        },
        None => FabricFactReadRefusal::UnknownRun {
            run_id: String::new(),
        },
    }
}

/// One `ProjectionFact`: shared envelope plus the arm name in
/// the proto's snake_case spelling. Only `report_published`
/// (payload assessed as a declared reference, AC4) and
/// `run_registered` external refs (declared, never forwarded)
/// carry payload into the core DTO; every other arm is
/// preserved by name and envelope, never folded by Boards.
fn fact_from_proto(fact: pb::ProjectionFact) -> FabricProjectionFact {
    use pb::projection_fact::Fact;
    // A fact without an envelope is off-contract wire data: it
    // decodes with an empty identity and fails core validation
    // at ingest instead of being silently placed in the stream.
    let envelope = fact
        .envelope
        .map(envelope_from_proto)
        .unwrap_or(FabricFactEnvelope {
            run_id: String::new(),
            sequence: 0,
            observed_at_unix: None,
            caused_by: None,
            origin: FabricFactOrigin::Unknown,
        });
    let (kind, report_published, external_refs) = match fact.fact {
        Some(Fact::RunRegistered(registered)) => {
            let refs = registered
                .registration
                .map(|registration| {
                    registration
                        .external_refs
                        .into_iter()
                        .map(|reference| FabricExternalRef {
                            system: reference.system,
                            reference: reference.reference,
                        })
                        .collect()
                })
                .unwrap_or_default();
            ("run_registered", None, refs)
        }
        Some(Fact::RunPhaseChanged(_)) => ("run_phase_changed", None, Vec::new()),
        Some(Fact::StageObserved(_)) => ("stage_observed", None, Vec::new()),
        Some(Fact::StepObserved(_)) => ("step_observed", None, Vec::new()),
        Some(Fact::StepProgressed(_)) => ("step_progressed", None, Vec::new()),
        Some(Fact::StageProgressed(_)) => ("stage_progressed", None, Vec::new()),
        Some(Fact::InteractionRaised(_)) => ("interaction_raised", None, Vec::new()),
        Some(Fact::InteractionResolved(_)) => ("interaction_resolved", None, Vec::new()),
        Some(Fact::ArtifactRecorded(_)) => ("artifact_recorded", None, Vec::new()),
        Some(Fact::RunConcluded(_)) => ("run_concluded", None, Vec::new()),
        Some(Fact::ParallelBranchStarted(_)) => ("parallel_branch_started", None, Vec::new()),
        Some(Fact::ParallelBranchFinished(_)) => ("parallel_branch_finished", None, Vec::new()),
        Some(Fact::ResourceLockChanged(_)) => ("resource_lock_changed", None, Vec::new()),
        Some(Fact::CompensationChanged(_)) => ("compensation_changed", None, Vec::new()),
        Some(Fact::SagaConcluded(_)) => ("saga_concluded", None, Vec::new()),
        Some(Fact::ReportPublished(report)) => (
            "report_published",
            Some(report_from_proto(report)),
            Vec::new(),
        ),
        Some(Fact::AttemptLost(_)) => ("attempt_lost", None, Vec::new()),
        Some(Fact::StashKept(_)) => ("stash_kept", None, Vec::new()),
        Some(Fact::StashImported(_)) => ("stash_imported", None, Vec::new()),
        None => ("unspecified", None, Vec::new()),
    };
    FabricProjectionFact {
        envelope,
        fact_kind: kind.to_string(),
        report_published,
        external_refs,
    }
}

fn envelope_from_proto(envelope: pb::FactEnvelope) -> FabricFactEnvelope {
    use pb::fact_envelope::Origin;
    let origin = match envelope.origin {
        Some(Origin::PipelineKProducer(producer)) => FabricFactOrigin::FromProducer {
            producer_run_id: producer.producer_run_id,
        },
        Some(Origin::FabricInternal(_)) => FabricFactOrigin::FabricOnly,
        // Explicit `OriginUnknown` and a wholly absent origin
        // both decode as Unknown, per the proto: absent is
        // never coerced to FabricOnly (AC1).
        Some(Origin::OriginUnknown(_)) | None => FabricFactOrigin::Unknown,
    };
    FabricFactEnvelope {
        run_id: envelope.run_id,
        sequence: envelope.sequence,
        observed_at_unix: envelope.observed_at.map(|stamp| stamp.seconds),
        caused_by: envelope.caused_by.and_then(causation_from_proto),
        origin,
    }
}

fn causation_from_proto(causation: pb::FactCausation) -> Option<FabricFactCausation> {
    use pb::fact_causation::Cause;
    match causation.cause {
        Some(Cause::CommandIssued(issued)) => Some(FabricFactCausation::CommandIssued {
            correlation: issued.correlation,
        }),
        Some(Cause::PrecedingFact(preceding)) => Some(FabricFactCausation::PrecedingFact {
            sequence: preceding.sequence,
        }),
        Some(Cause::ExternalSignal(signal)) => Some(FabricFactCausation::ExternalSignal {
            reference: signal.reference,
        }),
        None => None,
    }
}

fn report_from_proto(report: pb::ReportPublished) -> FabricReportPublished {
    let outcome = match i32::from(report.outcome) {
        1 => FabricReportOutcome::Published,
        2 => FabricReportOutcome::Skipped,
        3 => FabricReportOutcome::Failed,
        _ => FabricReportOutcome::Unspecified,
    };
    FabricReportPublished {
        name: report.name,
        outcome,
        stage_id: report.stage_id,
        reason: report.reason,
        bundle: report.bundle.map(|bundle| FabricReportBundle {
            publication_id: bundle.publication_id,
            format: bundle.format,
            entry_points: bundle.entry_points,
            members: bundle
                .members
                .into_iter()
                .map(|member| FabricReportMember {
                    rel_path: member.rel_path,
                    sha256: member.sha256,
                    size_bytes: member.size_bytes,
                    capture_id: member.capture_id,
                })
                .collect(),
        }),
    }
}

/// `GetRunStatusReply` body: snapshot, unchanged (no snapshot
/// travels), or the refused-read arm. Absent-run is not an arm
/// here; the server states it through the refusal reason.
fn status_reply_from_proto(reply: pb::GetRunStatusReply) -> FabricRunStatusReply {
    use pb::get_run_status_reply::Result;
    match reply.result {
        Some(Result::Snapshot(snapshot)) => {
            FabricRunStatusReply::Snapshot(snapshot_from_proto(snapshot))
        }
        Some(Result::Unchanged(_)) => FabricRunStatusReply::Unchanged,
        Some(Result::Refused(refused)) => FabricRunStatusReply::Refused {
            reason: refused.reason,
        },
        None => FabricRunStatusReply::Refused {
            reason: "reply carried no result arm".to_string(),
        },
    }
}

fn snapshot_from_proto(snapshot: pb::RunStatusSnapshotMessage) -> FabricRunStatusSnapshot {
    let coverage = snapshot.coverage.map(|coverage| FabricStatusCoverage {
        observed_through: coverage.observed_through,
        uncovered_through: coverage.uncovered_through,
        stream_ended: coverage.stream_ended,
        complete: coverage.complete,
    });
    FabricRunStatusSnapshot {
        run_id: snapshot.run_id,
        revision: snapshot.revision,
        display_name: snapshot.display_name,
        pipeline_key: snapshot.pipeline_key,
        state: snapshot
            .state
            .map(|state| state_from_proto(state))
            .unwrap_or_else(|| "unspecified".to_string()),
        coverage: coverage.unwrap_or(FabricStatusCoverage {
            observed_through: 0,
            uncovered_through: None,
            stream_ended: false,
            complete: false,
        }),
        phase: snapshot
            .phase
            .map(|phase| run_phase_from_proto(i32::from(phase))),
        worker: snapshot.worker,
        producer: snapshot.producer,
    }
}

/// `RunState` oneof arm name in the core snapshot's snake_case
/// vocabulary. An unset state message reads `unspecified`,
/// never a guessed arm.
fn state_from_proto(state: pb::RunState) -> String {
    use pb::run_state::State;
    match state.state {
        Some(State::Queued(_)) => "queued",
        Some(State::Starting(_)) => "starting",
        Some(State::Running(_)) => "running",
        Some(State::Waiting(_)) => "waiting",
        Some(State::Terminal(_)) => "terminal",
        Some(State::Lost(_)) => "lost",
        Some(State::AwaitingCapacity(_)) => "awaiting_capacity",
        None => "unspecified",
    }
    .to_string()
}

/// `RunPhaseChanged.RunPhase` word for the snapshot's optional
/// phase field, by its proto numeric value (1..5).
fn run_phase_from_proto(value: i32) -> String {
    match value {
        1 => "queued",
        2 => "starting",
        3 => "running",
        4 => "compiling",
        5 => "compiled",
        _ => "unspecified",
    }
    .to_string()
}

/// `CustodySnapshot` wire message to the core metadata DTO.
/// The wire `attempt` field has no core counterpart and is
/// dropped; sealed/held/takes_more/expired travel distinctly.
fn custody_from_proto(snapshot: pb::CustodySnapshot) -> FabricCustodySnapshot {
    FabricCustodySnapshot {
        sealed: snapshot
            .sealed
            .into_iter()
            .map(|object| FabricCustodyObject {
                name: object.name,
                digest: object.digest,
                size_bytes: object.size_bytes,
                reference: object.reference.map(|reference| FabricExternalRef {
                    system: reference.system,
                    reference: reference.reference,
                }),
                stage_id: object.stage_id,
            })
            .collect(),
        held: snapshot.held,
        takes_more: snapshot.takes_more,
        expired: snapshot.expired,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core_start(reexecution: FabricReexecution) -> FabricStartRunRequest {
        FabricStartRunRequest {
            pipeline_key: "hodei-boards".to_string(),
            display_name: "Hodei Boards execution".to_string(),
            parameters: vec![
                FabricRunParameter {
                    name: "mode".to_string(),
                    value: FabricParameterValue::Text {
                        value: "live".to_string(),
                    },
                },
                FabricRunParameter {
                    name: "lane".to_string(),
                    value: FabricParameterValue::Choice {
                        value: "a".to_string(),
                        choices: vec!["a".to_string(), "b".to_string()],
                    },
                },
                FabricRunParameter {
                    name: "verbose".to_string(),
                    value: FabricParameterValue::Flag { enabled: true },
                },
                FabricRunParameter {
                    name: "token".to_string(),
                    value: FabricParameterValue::Credential {
                        secret_ref: "vault/ref".to_string(),
                    },
                },
            ],
            correlation: Some("exec-wire-1".to_string()),
            command_id: "boards-fabric-cmd-abc".to_string(),
            job_id: Some("job-7".to_string()),
            reexecution,
        }
    }

    #[test]
    fn start_request_to_proto_carries_exact_pinned_fields() {
        let plain = start_request_to_proto(&core_start(FabricReexecution::NotTolerated));
        assert_eq!(plain.pipeline_key, "hodei-boards");
        assert_eq!(plain.display_name, "Hodei Boards execution");
        assert_eq!(plain.correlation.as_deref(), Some("exec-wire-1"));
        assert_eq!(plain.command_id, "boards-fabric-cmd-abc");
        assert_eq!(plain.job_id.as_deref(), Some("job-7"));
        assert_eq!(plain.reexecution, 0);
        assert_eq!(plain.parameters.len(), 4);
        assert!(matches!(
            plain.parameters[0].value,
            Some(pb::run_parameter::Value::Text(ref text)) if text.value == "live"
        ));
        assert!(matches!(
            plain.parameters[2].value,
            Some(pb::run_parameter::Value::Flag(ref flag)) if flag.enabled
        ));
        assert!(matches!(
            plain.parameters[3].value,
            Some(pb::run_parameter::Value::Credential(ref cred)) if cred.secret_ref == "vault/ref"
        ));
        let tolerated = start_request_to_proto(&core_start(FabricReexecution::Tolerated));
        assert_eq!(tolerated.reexecution, 1);
    }

    #[test]
    fn command_reply_arms_decode_to_typed_rejections() {
        use pb::command_reply::Result as ReplyResult;
        use pb::rejection::Reason;
        let accepted = command_reply_from_proto(pb::CommandReply {
            result: Some(ReplyResult::AcceptedRunId("run-42".to_string())),
        });
        assert_eq!(accepted, FabricCommandReply::Accepted("run-42".to_string()));
        let rejected = |reason: Reason| {
            command_reply_from_proto(pb::CommandReply {
                result: Some(ReplyResult::Rejected(pb::Rejection {
                    reason: Some(reason),
                })),
            })
        };
        assert_eq!(
            rejected(Reason::NotFound(pb::NotFound {
                kind: "pipeline".to_string(),
                id: "missing".to_string(),
            })),
            FabricCommandReply::Rejected(FabricRejection {
                kind: "not-found".to_string(),
                id: Some("missing".to_string()),
                detail: None,
            })
        );
        assert_eq!(
            rejected(Reason::NotPermitted(pb::NotPermitted {
                detail: "denied by policy".to_string(),
            })),
            FabricCommandReply::Rejected(FabricRejection {
                kind: "not-permitted".to_string(),
                id: None,
                detail: Some("denied by policy".to_string()),
            })
        );
        assert_eq!(
            rejected(Reason::UnsupportedVersion(pb::UnsupportedVersion {
                found: 9,
                supported: 1,
            })),
            FabricCommandReply::Rejected(FabricRejection {
                kind: "unsupported-version".to_string(),
                id: None,
                detail: Some("found 9 supported 1".to_string()),
            })
        );
    }

    fn envelope(
        run_id: &str,
        sequence: i64,
        origin: Option<pb::fact_envelope::Origin>,
    ) -> pb::FactEnvelope {
        pb::FactEnvelope {
            run_id: run_id.to_string(),
            sequence,
            observed_at: Some(prost_types::Timestamp {
                seconds: 1_900_000_000,
                nanos: 0,
            }),
            caused_by: Some(pb::FactCausation {
                cause: Some(pb::fact_causation::Cause::CommandIssued(
                    pb::CommandIssued {
                        correlation: "exec-wire-1".to_string(),
                    },
                )),
            }),
            origin,
        }
    }

    #[test]
    fn observe_page_decodes_origins_causation_and_report() {
        use pb::fact_envelope::Origin;
        use pb::projection_fact::Fact;
        let page = pb::FactPage {
            run_id: "run-1".to_string(),
            facts: vec![
                pb::ProjectionFact {
                    envelope: Some(envelope(
                        "run-1",
                        1,
                        Some(Origin::FabricInternal(pb::FabricInternal {})),
                    )),
                    fact: Some(Fact::RunRegistered(pb::RunRegistered {
                        registration: Some(pb::RunRegistration {
                            display_name: "Wire Run".to_string(),
                            pipeline_key: "hodei-boards".to_string(),
                            external_refs: vec![pb::ExternalRef {
                                system: "boards".to_string(),
                                reference: "TASK-1".to_string(),
                            }],
                        }),
                    })),
                },
                pb::ProjectionFact {
                    envelope: Some(envelope("run-1", 2, None)),
                    fact: Some(Fact::StageObserved(pb::StageObserved {
                        stage_id: "stage-1".to_string(),
                        name: "only".to_string(),
                        structure: None,
                    })),
                },
                pb::ProjectionFact {
                    envelope: Some(envelope(
                        "run-1",
                        3,
                        Some(Origin::PipelineKProducer(pb::PipelineKProducer {
                            producer_run_id: "prod-1".to_string(),
                        })),
                    )),
                    fact: Some(Fact::ReportPublished(pb::ReportPublished {
                        name: "summary".to_string(),
                        outcome: pb::report_published::Outcome::Published.into(),
                        stage_id: Some("stage-1".to_string()),
                        reason: None,
                        bundle: Some(pb::ReportBundle {
                            publication_id: "pub-1".to_string(),
                            format: "html".to_string(),
                            entry_points: vec!["index.html".to_string()],
                            members: vec![pb::ReportMember {
                                rel_path: "index.html".to_string(),
                                sha256: "a".repeat(64),
                                size_bytes: 10,
                                capture_id: Some("cap-1".to_string()),
                            }],
                        }),
                    })),
                },
            ],
            next_page_token: Some("tok-2".to_string()),
            complete: false,
            version: 1,
        };
        let reply = observe_reply_from_proto(pb::ObserveRunReply {
            result: Some(pb::observe_run_reply::Result::Page(page)),
        })
        .expect("page reply");
        let FabricObserveReply::Page(page) = reply else {
            panic!("expected page arm");
        };
        assert_eq!(page.run_id, "run-1");
        assert_eq!(page.next_page_token.as_deref(), Some("tok-2"));
        assert!(!page.complete);
        let registered = &page.facts[0];
        assert_eq!(registered.fact_kind, "run_registered");
        assert_eq!(registered.envelope.origin, FabricFactOrigin::FabricOnly);
        assert_eq!(registered.envelope.observed_at_unix, Some(1_900_000_000));
        assert_eq!(
            registered.envelope.caused_by,
            Some(FabricFactCausation::CommandIssued {
                correlation: "exec-wire-1".to_string(),
            })
        );
        assert_eq!(registered.external_refs.len(), 1);
        assert_eq!(registered.external_refs[0].reference, "TASK-1");
        // Absent origin decodes Unknown, never FabricOnly (AC1).
        assert_eq!(page.facts[1].envelope.origin, FabricFactOrigin::Unknown);
        assert_eq!(page.facts[1].fact_kind, "stage_observed");
        let report_fact = &page.facts[2];
        assert_eq!(
            report_fact.envelope.origin,
            FabricFactOrigin::FromProducer {
                producer_run_id: "prod-1".to_string()
            }
        );
        let report = report_fact
            .report_published
            .as_ref()
            .expect("report payload");
        assert_eq!(report.outcome, FabricReportOutcome::Published);
        let bundle = report.bundle.as_ref().expect("bundle");
        assert_eq!(bundle.publication_id, "pub-1");
        assert_eq!(bundle.members[0].capture_id.as_deref(), Some("cap-1"));
    }

    #[test]
    fn observe_refusals_decode_each_arm() {
        use pb::fact_read_refused::Reason;
        let refused = |reason: Reason| {
            observe_reply_from_proto(pb::ObserveRunReply {
                result: Some(pb::observe_run_reply::Result::Refused(
                    pb::FactReadRefused {
                        reason: Some(reason),
                    },
                )),
            })
            .expect("refusal reply")
        };
        assert_eq!(
            refused(Reason::UnknownRun(pb::UnknownRun {
                run_id: "ghost".to_string()
            })),
            FabricObserveReply::Refused(FabricFactReadRefusal::UnknownRun {
                run_id: "ghost".to_string(),
            })
        );
        assert_eq!(
            refused(Reason::CursorBeforeStart(pb::CursorBeforeStart {
                after_sequence: -5,
                first_sequence: 1,
            })),
            FabricObserveReply::Refused(FabricFactReadRefusal::CursorBeforeStart {
                after_sequence: -5,
                first_sequence: 1,
            })
        );
        assert_eq!(
            refused(Reason::NonPositiveLimit(pb::NonPositiveLimit { limit: 0 })),
            FabricObserveReply::Refused(FabricFactReadRefusal::NonPositiveLimit { limit: 0 })
        );
        assert_eq!(
            refused(Reason::UnmappedEvent(pb::UnmappedEvent {
                run_id: "run-1".to_string(),
                after_sequence: 4,
                kind: "mystery".to_string(),
            })),
            FabricObserveReply::Refused(FabricFactReadRefusal::UnmappedEvent {
                run_id: "run-1".to_string(),
                after_sequence: 4,
                kind: "mystery".to_string(),
            })
        );
        assert_eq!(
            refused(Reason::EventVersionTooNew(pb::EventVersionTooNew {
                run_id: "run-1".to_string(),
                after_sequence: 4,
                event_version: 99,
                kind: "future".to_string(),
            })),
            FabricObserveReply::Refused(FabricFactReadRefusal::EventVersionTooNew {
                run_id: "run-1".to_string(),
                after_sequence: 4,
                event_version: 99,
                kind: "future".to_string(),
            })
        );
        // An unset oneof is off-contract wire data, not a refusal.
        assert!(matches!(
            observe_reply_from_proto(pb::ObserveRunReply { result: None }),
            Err(FabricServiceError::Transport(_))
        ));
    }

    #[test]
    fn status_snapshot_unchanged_and_refused_decode() {
        use pb::get_run_status_reply::Result as StatusResult;
        let snapshot = status_reply_from_proto(pb::GetRunStatusReply {
            result: Some(StatusResult::Snapshot(pb::RunStatusSnapshotMessage {
                run_id: "run-1".to_string(),
                revision: "f3.deadbeef".to_string(),
                display_name: "Wire Run".to_string(),
                pipeline_key: "hodei-boards".to_string(),
                state: Some(pb::RunState {
                    state: Some(pb::run_state::State::Running(pb::Running {})),
                }),
                coverage: Some(pb::RunStatusCoverageMessage {
                    observed_through: 3,
                    uncovered_through: Some(2),
                    stream_ended: false,
                    complete: false,
                }),
                phases: vec![pb::RunStatusPhaseMessage {
                    stage_id: "stage-1".to_string(),
                    name: "only".to_string(),
                    status: None,
                    started_at_millis: Some(1_900_000_000_000),
                    finished_at_millis: None,
                }],
                phase: Some(i32::from(pb::run_phase_changed::RunPhase::Running)),
                worker: Some("worker-1".to_string()),
                producer: None,
            })),
        });
        let FabricRunStatusReply::Snapshot(snapshot) = snapshot else {
            panic!("expected snapshot arm");
        };
        assert_eq!(snapshot.run_id, "run-1");
        assert_eq!(snapshot.revision, "f3.deadbeef");
        assert_eq!(snapshot.state, "running");
        assert_eq!(snapshot.coverage.observed_through, 3);
        assert_eq!(snapshot.coverage.uncovered_through, Some(2));
        assert!(!snapshot.coverage.complete);
        assert_eq!(snapshot.phase.as_deref(), Some("running"));
        assert_eq!(snapshot.worker.as_deref(), Some("worker-1"));
        assert_eq!(snapshot.producer, None);
        let unchanged = status_reply_from_proto(pb::GetRunStatusReply {
            result: Some(StatusResult::Unchanged(pb::Unchanged {})),
        });
        assert_eq!(unchanged, FabricRunStatusReply::Unchanged);
        let refused = status_reply_from_proto(pb::GetRunStatusReply {
            result: Some(StatusResult::Refused(pb::RunStatusRefused {
                reason: "read failed".to_string(),
            })),
        });
        assert_eq!(
            refused,
            FabricRunStatusReply::Refused {
                reason: "read failed".to_string()
            }
        );
    }

    #[test]
    fn custody_snapshot_decodes_metadata_only() {
        let custody = custody_from_proto(pb::CustodySnapshot {
            sealed: vec![pb::CustodyObject {
                name: "index.html".to_string(),
                digest: format!("sha256:{}", "b".repeat(64)),
                size_bytes: 20,
                reference: Some(pb::ExternalRef {
                    system: "boards".to_string(),
                    reference: "TASK-1".to_string(),
                }),
                stage_id: Some("stage-1".to_string()),
                attempt: Some(3),
            }],
            held: vec!["held.bin".to_string()],
            takes_more: true,
            expired: false,
        });
        assert_eq!(custody.sealed.len(), 1);
        assert_eq!(custody.sealed[0].name, "index.html");
        assert_eq!(custody.sealed[0].stage_id.as_deref(), Some("stage-1"));
        assert_eq!(
            custody.sealed[0]
                .reference
                .as_ref()
                .map(|reference| reference.reference.as_str()),
            Some("TASK-1")
        );
        assert_eq!(custody.held, vec!["held.bin".to_string()]);
        assert!(custody.takes_more);
        assert!(custody.seals_digest(&"b".repeat(64)));
    }

    #[tokio::test]
    async fn endpoint_normalization_and_empty_refusal() {
        let driver = WireFabricDriver::connect_lazy("127.0.0.1:50051").expect("lazy driver");
        assert_eq!(driver.endpoint(), "http://127.0.0.1:50051");
        let driver = WireFabricDriver::connect_lazy("http://127.0.0.1:50051").expect("lazy driver");
        assert_eq!(driver.endpoint(), "http://127.0.0.1:50051");
        assert!(matches!(
            WireFabricDriver::connect_lazy("  "),
            Err(FabricServiceError::Transport(_))
        ));
    }
}
