//! Durable Fabric adapter service (HDB-38 / INT-02).
//!
//! Composes the INT-01 execution service instead of duplicating
//! it: the mapping is built only for requests actually issued
//! through the execution outbox, and every adapter record lives in
//! the same operation journal as operational receipts (mapping,
//! run link, observed facts, cursor versions, status and custody
//! snapshots, start attempts). Records are insert-only and
//! payload-bound, exactly like execution receipts: replaying the
//! same bytes is a duplicate, different bytes under one key are a
//! conflict, never a silent replacement.
//!
//! Observation resumes from the persisted cursor ledger: the next
//! `ObserveRun` call passes the stored page token, facts are
//! recorded once per `(origin, sequence)` identity, and coverage
//! (gaps, partial pages, status edges) is recomputed from stored
//! state on every projection. Observing never starts anything:
//! the observe/status/custody methods take no authorization and
//! hold no start capability. Starting exists only behind
//! [`crate::fabric_adapter::FabricService::start_run`], which re-checks route, endpoint
//! and authorization at call time (AC6); a Factory-route request
//! is refused there even though it may be linked and observed.
//!
//! Transport is the [`crate::fabric_adapter::FabricDriver`] seam over the pinned proto's
//! messages. The JSON fixture driver (proto-shaped
//! pages/custody/status) exercises the adapter hermetically; the
//! `fabric-wire` feature adds the real gRPC driver
//! (`WireFabricDriver` in `fabric_wire`) against a
//! configured endpoint. Without either, driver operations fail
//! honest `not-run`, never dressed as a live receipt (AC5).
//! Listing publications consults custody metadata only: no
//! method here downloads artifact bytes.
//!
//! Criterion traceability (HDB-94 / DIST-INT1) composes those
//! stored references into one legible chain per criterion —
//! criterion, revision (task revision plus the GIT3 confirmed
//! push commit), Fabric execution, and artifact references —
//! without becoming a CI: no pipeline is started or executed
//! here, no artifact byte is downloaded, and no Fabric result
//! ever accepts a task or a criterion. Acceptance stays a
//! Boards criterion decision; a green run only speaks for the
//! revision it actually ran against. Captured GIT4 rewrites
//! supersede that revision leg exactly like evidence freshness
//! does, and the repeat view names, by reference only, what
//! must be re-run after a change.
//!
//! Shared-validation pilot (HDB-148): two issued requests whose
//! source, policy, revision and authorized identity match
//! ([`crate::fabric_adapter::validation_equivalence_key`]) may observe one execution:
//! the owner starts or locally runs it once and journals a
//! `fabric-share` binding, and each equivalent observer reads
//! the owner's stored projection through its own binding
//! instead of starting or executing again. Any leg differing
//! refuses sharing before any work runs. Detaching one observer
//! journals a new share version and touches neither the owner
//! nor other observers. Without a Fabric endpoint the same
//! sharing runs locally through the reference executor and the
//! report states the executions avoided; no network service is
//! invented, and live Fabric interoperability stays `not-run`
//! in builds without a configured endpoint.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::{
    assess_publication, build_start_run_request, rewrite_terminal, sha256_hex, EvidenceRecord,
    ExecutionRequest, FabricCommandReply, FabricCoverageReport, FabricCursorLedger,
    FabricCustodySnapshot, FabricError, FabricFactIdentity, FabricFactPage, FabricIdentity,
    FabricMapping, FabricObserveReply, FabricProjectionFact, FabricPublicationRef,
    FabricReexecution, FabricRunParameter, FabricRunStatusReply, FabricRunStatusSnapshot,
    FabricStartAuthorization, FabricStartRunRequest, FabricStartSpec, PushPublication,
    PushRefState, ReferenceExecutor, RewritePair, FABRIC_PROTO_REVISION,
};
use hodei_boards_store::{payload_hash, OpStoreError, OperationStore, OperationalReceiptInput};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::task_context::{default_source_id, LOCAL_ACCOUNT};
use crate::task_execution::{local_store_path, ExecutionService, ExecutionServiceError};

/// Operational receipt kind holding the Fabric mapping.
pub const FABRIC_MAPPING_KIND: &str = "fabric-mapping";
/// Operational receipt kind holding the Fabric run link.
pub const FABRIC_RUNLINK_KIND: &str = "fabric-runlink";
/// Operational receipt kind holding one observed fact.
pub const FABRIC_FACT_KIND: &str = "fabric-fact";
/// Operational receipt kind holding one cursor ledger version.
pub const FABRIC_CURSOR_KIND: &str = "fabric-cursor";
/// Operational receipt kind holding one status snapshot version.
pub const FABRIC_STATUS_KIND: &str = "fabric-status";
/// Operational receipt kind holding one custody snapshot version.
pub const FABRIC_CUSTODY_KIND: &str = "fabric-custody";
/// Operational receipt kind holding one start attempt.
pub const FABRIC_START_KIND: &str = "fabric-start";
/// Operational receipt kind holding one shared-validation
/// binding version (HDB-148 pilot).
pub const FABRIC_SHARE_KIND: &str = "fabric-share";

/// Failure of a Fabric adapter call. Messages carry no values from
/// another scope beyond the caller's own request/run identities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FabricServiceError {
    /// The typed Fabric contract refused the input.
    Contract(FabricError),
    /// The INT-01 execution service refused or failed.
    Execution(ExecutionServiceError),
    /// No issued request / no mapping for the caller.
    NotFound,
    /// A mapping exists but no Fabric run is linked yet.
    NoRunLinked,
    /// Same mapping identity with different content.
    MappingConflict {
        /// Request identity the caller presented.
        request_id: String,
    },
    /// A different Fabric run was linked for the same request.
    RunLinkConflict {
        /// Request identity the caller presented.
        request_id: String,
    },
    /// Observed data named a different run than the linked one.
    ForeignRun,
    /// Source, policy, revision or authorized identity differ:
    /// the two requests are not validation-equivalent and must
    /// never share an execution (HDB-148).
    NotEquivalent {
        /// Observer request identity the caller presented.
        observer_request_id: String,
        /// Owner request identity the caller presented.
        owner_request_id: String,
    },
    /// A share binding already exists with different content, or
    /// the owner run was already linked by an incompatible mode.
    ShareConflict {
        /// Request identity the caller presented.
        request_id: String,
    },
    /// The local reference execution produced no admitted run to
    /// share, so there is no execution receipt to observe.
    LocalRejected {
        /// Owner request identity that was executed locally.
        request_id: String,
    },
    /// The driver transport failed or answered off-contract.
    Transport(String),
    /// The durable journal failed; fail-closed, never treated free.
    Storage(OpStoreError),
}

impl std::fmt::Display for FabricServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Contract(error) => write!(f, "{error}"),
            Self::Execution(error) => write!(f, "{error}"),
            Self::NotFound => f.write_str("fabric mapping not found"),
            Self::NoRunLinked => f.write_str("no fabric run linked for this request"),
            Self::MappingConflict { request_id } => {
                write!(
                    f,
                    "fabric mapping {request_id} exists with different content"
                )
            }
            Self::RunLinkConflict { request_id } => {
                write!(f, "fabric run link {request_id} already names another run")
            }
            Self::ForeignRun => f.write_str("fabric data belongs to a foreign run"),
            Self::NotEquivalent {
                observer_request_id,
                owner_request_id,
            } => write!(
                f,
                "requests {observer_request_id} and {owner_request_id} are not validation-equivalent"
            ),
            Self::ShareConflict { request_id } => {
                write!(f, "fabric share {request_id} exists with different content")
            }
            Self::LocalRejected { request_id } => {
                write!(f, "local execution of {request_id} admitted no run")
            }
            Self::Transport(reason) => write!(f, "fabric transport: {reason}"),
            Self::Storage(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for FabricServiceError {}

impl From<FabricError> for FabricServiceError {
    fn from(error: FabricError) -> Self {
        match error {
            FabricError::ForeignRun => Self::ForeignRun,
            other => Self::Contract(other),
        }
    }
}

impl From<ExecutionServiceError> for FabricServiceError {
    fn from(error: ExecutionServiceError) -> Self {
        Self::Execution(error)
    }
}

impl From<OpStoreError> for FabricServiceError {
    fn from(error: OpStoreError) -> Self {
        Self::Storage(error)
    }
}

/// Transport seam over the pinned Fabric control service: the two
/// start RPCs, paginated observation, conditional status and
/// custody metadata. There is deliberately no artifact-download
/// method on this seam: listing never fetches bytes (AC4), and
/// there is no `ListReports` RPC to call because the proto has
/// none — publications arrive as `ReportPublished` facts (AC3).
#[async_trait]
pub trait FabricDriver: Send + Sync {
    /// `StartRun`: plain admission.
    async fn start_run(
        &self,
        request: &FabricStartRunRequest,
    ) -> Result<FabricCommandReply, FabricServiceError>;

    /// `StartReexecutableRun`: admission tolerating re-execution.
    async fn start_reexecutable_run(
        &self,
        request: &FabricStartRunRequest,
    ) -> Result<FabricCommandReply, FabricServiceError>;

    /// `ObserveRun`: one page after the given opaque token.
    async fn observe_run(
        &self,
        run_id: &str,
        after_page_token: Option<&str>,
        limit: i32,
    ) -> Result<FabricObserveReply, FabricServiceError>;

    /// `GetRunStatus`: conditional on the held revision.
    async fn get_run_status(
        &self,
        run_id: &str,
        if_revision: Option<&str>,
    ) -> Result<FabricRunStatusReply, FabricServiceError>;

    /// `ReadCustody` metadata capability. `Ok(None)` means this
    /// deployment has no custody capability to consult; that is a
    /// stated limitation, not an error and not availability.
    async fn read_custody(
        &self,
        run_id: &str,
    ) -> Result<Option<FabricCustodySnapshot>, FabricServiceError>;
}

/// JSON fixture driver: replays proto-shaped pages (in token-chain
/// order), one start reply, one status reply and an optional
/// custody snapshot from a document mirroring the pinned proto's
/// messages. Every call is logged so tests can prove what the
/// adapter did — and did not — ask for.
pub struct JsonFixtureFabricDriver {
    start_reply: Option<FabricCommandReply>,
    pages_by_after_token: BTreeMap<Option<String>, FabricFactPage>,
    status_reply: Option<FabricRunStatusReply>,
    custody: Option<FabricCustodySnapshot>,
    calls: Arc<Mutex<Vec<String>>>,
}

impl JsonFixtureFabricDriver {
    /// Builds the driver from a proto-shaped JSON document:
    /// `{"start_reply":…, "pages":[<FabricFactPage>…],
    /// "status":…, "custody":…}`. Pages chain by their
    /// `next_page_token`; `custody` absent means no capability.
    pub fn from_json(value: &serde_json::Value) -> Result<Self, FabricServiceError> {
        fn transport<T>(value: &serde_json::Value, field: &str) -> Result<T, FabricServiceError>
        where
            T: serde::de::DeserializeOwned,
        {
            serde_json::from_value(value.clone())
                .map_err(|_| FabricServiceError::Transport(format!("fixture field {field}")))
        }
        let mut pages_by_after_token = BTreeMap::new();
        let mut after: Option<String> = None;
        if let Some(pages) = value.get("pages").and_then(serde_json::Value::as_array) {
            for page_value in pages {
                let page: FabricFactPage = transport(page_value, "pages")?;
                let next = page.next_page_token.clone();
                pages_by_after_token.insert(after, page);
                after = next;
            }
        }
        Ok(Self {
            start_reply: value
                .get("start_reply")
                .map(|reply| transport(reply, "start_reply"))
                .transpose()?,
            pages_by_after_token,
            status_reply: value
                .get("status")
                .map(|reply| transport(reply, "status"))
                .transpose()?,
            custody: value
                .get("custody")
                .filter(|custody| !custody.is_null())
                .map(|custody| transport(custody, "custody"))
                .transpose()?,
            calls: Arc::new(Mutex::new(Vec::new())),
        })
    }

    /// Builds the driver from a JSON fixture file.
    pub fn from_file(path: &std::path::Path) -> Result<Self, FabricServiceError> {
        let text = std::fs::read_to_string(path)
            .map_err(|_| FabricServiceError::Transport("fixture file unreadable".to_string()))?;
        let value: serde_json::Value = serde_json::from_str(&text)
            .map_err(|_| FabricServiceError::Transport("fixture file is not JSON".to_string()))?;
        Self::from_json(&value)
    }

    /// Ordered log of driver calls as `Rpc:detail` strings.
    pub async fn calls(&self) -> Vec<String> {
        self.calls.lock().await.clone()
    }

    async fn record(&self, entry: String) {
        self.calls.lock().await.push(entry);
    }
}

#[async_trait]
impl FabricDriver for JsonFixtureFabricDriver {
    async fn start_run(
        &self,
        request: &FabricStartRunRequest,
    ) -> Result<FabricCommandReply, FabricServiceError> {
        self.record(format!("StartRun:{}", request.command_id))
            .await;
        self.start_reply.clone().ok_or_else(|| {
            FabricServiceError::Transport("fixture defines no start reply".to_string())
        })
    }

    async fn start_reexecutable_run(
        &self,
        request: &FabricStartRunRequest,
    ) -> Result<FabricCommandReply, FabricServiceError> {
        self.record(format!("StartReexecutableRun:{}", request.command_id))
            .await;
        self.start_reply.clone().ok_or_else(|| {
            FabricServiceError::Transport("fixture defines no start reply".to_string())
        })
    }

    async fn observe_run(
        &self,
        _run_id: &str,
        after_page_token: Option<&str>,
        limit: i32,
    ) -> Result<FabricObserveReply, FabricServiceError> {
        self.record(format!(
            "ObserveRun:{}:{}",
            after_page_token.unwrap_or("start"),
            limit
        ))
        .await;
        if limit <= 0 {
            return Ok(FabricObserveReply::Refused(
                hodei_boards_core::FabricFactReadRefusal::NonPositiveLimit { limit },
            ));
        }
        match self
            .pages_by_after_token
            .get(&after_page_token.map(str::to_string))
        {
            Some(page) => Ok(FabricObserveReply::Page(page.clone())),
            None => Ok(FabricObserveReply::Page(FabricFactPage {
                run_id: _run_id.to_string(),
                facts: Vec::new(),
                next_page_token: None,
                complete: true,
                version: 1,
            })),
        }
    }

    async fn get_run_status(
        &self,
        _run_id: &str,
        if_revision: Option<&str>,
    ) -> Result<FabricRunStatusReply, FabricServiceError> {
        self.record(format!("GetRunStatus:{}", if_revision.unwrap_or("none")))
            .await;
        self.status_reply.clone().ok_or_else(|| {
            FabricServiceError::Transport("fixture defines no status reply".to_string())
        })
    }

    async fn read_custody(
        &self,
        _run_id: &str,
    ) -> Result<Option<FabricCustodySnapshot>, FabricServiceError> {
        self.record("ReadCustody".to_string()).await;
        Ok(self.custody.clone())
    }
}

/// Boards' link from one request to its Fabric run. Written once
/// per request: by an accepted start (`via="start-run"`) or by an
/// explicit observation link for work admitted elsewhere (for
/// example by Factory, `via="observed"`). The run id is the
/// provider's own text; Boards derives nothing from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricRunLink {
    /// Request this link binds.
    pub request_id: String,
    /// Fabric-minted run identity, verbatim.
    pub fabric_run_id: String,
    /// How the link was established.
    pub via: String,
    /// Mapping command identity at link time.
    pub command_id: String,
    /// Mapping correlation at link time.
    pub correlation: String,
}

/// One journaled start attempt and the provider's reply body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricStartAttempt {
    /// Request the start was for.
    pub request_id: String,
    /// RPC invoked (`StartRun` or `StartReexecutableRun`).
    pub rpc: String,
    /// Command identity sent.
    pub command_id: String,
    /// Correlation sent.
    pub correlation: String,
    /// Fabric-assigned run id, when admitted.
    pub accepted_run_id: Option<String>,
    /// Refusal arm, when refused in the body.
    pub rejected_kind: Option<String>,
    /// Digest of the executed start-spec policy leg (pipeline,
    /// sorted parameters, re-execution tolerance) for HDB-148
    /// sharing contrast; empty on attempts journaled before the
    /// pilot recorded it. Labels (display name, job id) excluded.
    #[serde(default)]
    pub spec_hash: String,
}

/// Report of registering a mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterReport {
    /// The stored mapping.
    pub mapping: FabricMapping,
    /// Whether this call replayed an existing mapping.
    pub replayed: bool,
}

/// Report of one start attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartReport {
    /// Request identity.
    pub request_id: String,
    /// RPC invoked.
    pub rpc: String,
    /// Command identity sent to Fabric.
    pub command_id: String,
    /// Correlation sent to Fabric.
    pub correlation: String,
    /// Fabric-assigned run id, when admitted.
    pub accepted_run_id: Option<String>,
    /// Typed refusal body, when refused.
    pub rejected: Option<hodei_boards_core::FabricRejection>,
    /// Whether the run link now names the admitted run.
    pub linked: bool,
}

/// Report of ingesting one observed page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObserveReport {
    /// `page` or `refused`.
    pub status: String,
    /// Refusal arm tag, when refused.
    pub refusal_tag: Option<String>,
    /// Facts newly recorded by this page.
    pub new_facts: usize,
    /// Facts skipped as `(origin, sequence)` duplicates.
    pub duplicates: u64,
    /// Coverage after this page.
    pub coverage: FabricCoverageReport,
    /// Cursor token for the next call.
    pub cursor_token: Option<String>,
    /// Pages ingested in total for this request.
    pub pages_ingested: u64,
}

/// Report of a bounded observation loop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObserveAllReport {
    /// Per-page reports in ingestion order.
    pub pages: Vec<ObserveReport>,
    /// Final coverage over all ingested pages.
    pub coverage: FabricCoverageReport,
}

/// Report of a status refresh.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusReport {
    /// `snapshot`, `unchanged` or `refused`.
    pub state: String,
    /// Held revision after this refresh, when any.
    pub revision: Option<String>,
    /// Refusal reason text, when refused.
    pub reason: Option<String>,
}

/// Report of a custody consultation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustodyReport {
    /// Whether a custody capability answered at all.
    pub capability_available: bool,
    /// Sealed objects in the held snapshot.
    pub sealed_count: usize,
    /// Whether the held snapshot states more exists.
    pub takes_more: bool,
    /// Whether the held snapshot is expired.
    pub expired: bool,
}

/// Boards-side Fabric projection over one mapping: distinct
/// references, sorted observed facts, coverage with visible gaps
/// and partial edges, held status/custody, declared publication
/// references with their AG-03 evidence records, and start
/// attempts. `live_fabric_interop` is `not-run` in this build:
/// the projection is stored evidence, not a live receipt (AC5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricProjection {
    /// Persisted mapping.
    pub mapping: FabricMapping,
    /// Linked Fabric run identity, when linked.
    pub fabric_run_id: Option<String>,
    /// How the run was linked, when linked.
    pub run_link_via: Option<String>,
    /// Observed facts sorted by `(sequence, origin)`.
    pub facts: Vec<FabricProjectionFact>,
    /// Coverage verdict over stored state.
    pub coverage: FabricCoverageReport,
    /// Cursor token for the next observation, when held.
    pub cursor_token: Option<String>,
    /// Pages ingested so far.
    pub pages_ingested: u64,
    /// Latest held status snapshot, when any.
    pub status: Option<FabricRunStatusSnapshot>,
    /// Latest held custody snapshot, when any was consulted.
    pub custody: Option<FabricCustodySnapshot>,
    /// Declared publication references assessed against custody.
    pub publications: Vec<FabricPublicationRef>,
    /// AG-03 evidence records for those publications.
    pub publication_evidence: Vec<EvidenceRecord>,
    /// Journaled start attempts.
    pub start_attempts: Vec<FabricStartAttempt>,
    /// Pinned proto revision interpreted here.
    pub proto_revision: String,
    /// Live interoperability state of this build: `not-run`.
    pub live_fabric_interop: &'static str,
}

/// Revision context a caller supplies to compose traces
/// (HDB-94). Every field is an already-existing reference:
/// the current task-file revision, the current code revision
/// (HEAD or the newly confirmed commit), the GIT3 push
/// publication registry record, and the GIT4 captured rewrite
/// pairs. Absent fields demand nothing: with no current code
/// revision supplied, currency is judged on the task revision
/// and on rewrites alone, exactly like the pre-existing
/// freshness derivations. Boards reads these references; it
/// computes no revision and runs no pipeline to obtain them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FabricTraceContext {
    /// Task-file revision observed now, when demanded.
    pub current_task_revision: Option<String>,
    /// Code revision observed now, when demanded. When set, a
    /// trace speaks for current only with a confirmed commit
    /// equal to it.
    pub current_code_revision: Option<String>,
    /// GIT3 push publication whose confirmed ref supplies the
    /// code-revision leg, when the caller has one.
    pub confirmed_push: Option<PushPublication>,
    /// GIT4 captured rewrite pairs (`post-rewrite` origins and
    /// destinations), conserved verbatim.
    pub rewrites: Vec<RewritePair>,
}

/// One artifact member reference inside a traced publication:
/// path, digest and size as declared. References only — this
/// shape carries no bytes and downloading is never implied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricTraceMember {
    /// Bundle-relative member path as declared.
    pub rel_path: String,
    /// Bare lowercase-hex SHA-256 digest as declared.
    pub sha256: String,
    /// Declared member size in bytes.
    pub size_bytes: i64,
}

/// One reported artifact leg of a criterion trace: the declared
/// publication reference plus the AG-03 evidence record it
/// supports, enriched with the confirmed commit as its code
/// revision so GIT4 rewrite assessment applies to it verbatim.
/// Custody availability travels with the reference; it never
/// accredits the criterion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricTracePublication {
    /// Report name as declared.
    pub name: String,
    /// Declared outcome wire name (`published`, `failed`, …).
    pub outcome: String,
    /// Custody availability wire name.
    pub availability: String,
    /// Typed publication identity value, when a bundle was named.
    pub publication_id: Option<String>,
    /// Producer reason text verbatim, when stated. On a failed
    /// publication this is the specific diagnostic, preserved
    /// as-is rather than folded into a generic failure.
    pub reason: Option<String>,
    /// Member references as declared (never bytes).
    pub members: Vec<FabricTraceMember>,
    /// AG-03 evidence record for this publication, with its
    /// code revision set to the confirmed commit when the push
    /// leg is unambiguous.
    pub evidence_record: EvidenceRecord,
    /// Always false, copied from the publication reference: a
    /// declared publication never accredits its criterion.
    pub accredits_criterion: bool,
}

/// Criterion-to-artifact trace of one Fabric execution
/// (HDB-94): criterion identity and text, task revision, the
/// confirmed commit leg, the Fabric run and its held status,
/// and every reported artifact reference. `reasons` names why
/// this trace does not speak for the current revision (empty
/// when it does); `diagnostics` preserves the specific texts
/// behind those reasons. A trace never accepts anything:
/// `task_accepted` and `accredits_criterion` are structurally
/// false even for a green, custody-sealed run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricCriterionTrace {
    /// Visible task identifier from the mapping identity.
    pub task_id: String,
    /// Stable criterion identity (SHA-256 of its observed text).
    pub criterion_hash: String,
    /// Criterion text snapshot bound at issuance.
    pub criterion_text: String,
    /// Task-file revision bound at issuance.
    pub task_revision: String,
    /// Confirmed commit of the selected GIT3 ref, when the
    /// push leg is unambiguous for this task.
    pub confirmed_commit: Option<String>,
    /// Remote ref of the selected confirmed ref, when any.
    pub confirmed_ref: Option<String>,
    /// Publication state of the selected ref (`confirmed` or
    /// `integrated`), when any.
    pub push_state: Option<String>,
    /// Terminal commit a captured rewrite superseded the
    /// confirmed commit with, when known under this context.
    pub superseded_by: Option<String>,
    /// INT-01 request identity this trace binds.
    pub request_id: String,
    /// Fabric run identity, when linked or observed.
    pub fabric_run_id: Option<String>,
    /// Held status state verbatim as observed, when any.
    pub execution_state: Option<String>,
    /// Held status compound revision verbatim, when any.
    pub status_revision: Option<String>,
    /// Reported artifact references with their evidence records.
    pub publications: Vec<FabricTracePublication>,
    /// Specific preserved diagnostics: failed publication
    /// reasons, custody limitations, coverage reasons, start
    /// rejection kinds and push diagnostics, verbatim.
    pub diagnostics: Vec<String>,
    /// Blocking reasons this trace does not speak for the
    /// current revision under its build context; empty when it
    /// does. Tokens are stable (`stale-task-revision`,
    /// `superseded-by-rewrite:<terminal>`,
    /// `execution-failed:<name>:<reason>`, …).
    pub reasons: Vec<String>,
    /// Whether this trace speaks for the current revision
    /// under its build context. Speaking for a revision is not
    /// acceptance and accredits nothing by itself.
    pub speaks_for_current_revision: bool,
    /// Always false: a Fabric result never accredits a
    /// criterion on its own.
    pub accredits_criterion: bool,
    /// Always false: a green pipeline never accepts the task.
    /// Acceptance remains a Boards criterion decision recorded
    /// through the evidence surfaces.
    pub task_accepted: bool,
    /// Why acceptance is not derived here, stated on every trace.
    pub acceptance_note: String,
}

/// One criterion that must be repeated after a change
/// (HDB-94), named by reference only: the reasons it has no
/// current trace, and the previous run, publication and member
/// references it replaces. No artifact bytes are needed — or
/// fetched — to decide the repetition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricRepeatEntry {
    /// Visible task identifier.
    pub task_id: String,
    /// Stable criterion identity to repeat.
    pub criterion_hash: String,
    /// Criterion text snapshot.
    pub criterion_text: String,
    /// Sorted blocking reasons unioned from the group's traces
    /// under the view context.
    pub reasons: Vec<String>,
    /// Sorted previous references superseded by the repetition:
    /// `fabric-run:<id>`, `publication:<id>` and
    /// `member:<rel-path>@<sha256>` strings. References only.
    pub previous_references: Vec<String>,
}

/// Selection over traces of (possibly several) criteria under
/// one current context (HDB-94). Only exact re-deliveries
/// collapse to one trace; any differing snapshot of the same
/// execution is preserved, never silently dropped. Per criterion the
/// deterministic current trace is selected when one speaks for
/// the current revision, every other trace is preserved in
/// `history` by reference, and criteria with no current trace
/// appear in `repeat_needed`. A late result for an older
/// revision therefore never replaces the current trace, in
/// either arrival order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct FabricRepeatView {
    /// Selected current trace per criterion with one, in
    /// (task, criterion) order. Selection is not acceptance.
    pub current: Vec<FabricCriterionTrace>,
    /// Every non-selected trace preserved as history by
    /// reference: late, stale, superseded, failed and extra
    /// current references alike.
    pub history: Vec<FabricCriterionTrace>,
    /// Criteria with no current trace under the view context,
    /// in (task, criterion) order.
    pub repeat_needed: Vec<FabricRepeatEntry>,
    /// Traces dropped as exact re-deliveries of an execution
    /// already present in the input.
    pub duplicates_collapsed: usize,
}

/// One journaled shared-validation binding (HDB-148 pilot): an
/// observer request reading the owner's execution through this
/// record instead of starting or executing its own. Versions are
/// append-only like every other adapter ledger: `active` binds,
/// `detached` (written by cancelling that observer) unbinds only
/// this observer; the owner's receipts and every other
/// observer's binding stay untouched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FabricShare {
    /// Observer request this binding serves.
    pub request_id: String,
    /// Owner request whose execution is observed.
    pub owner_request_id: String,
    /// Equivalence key both requests matched on.
    pub equivalence_key: String,
    /// Shared run identity, verbatim (Fabric-minted or the local
    /// reference run reference).
    pub fabric_run_id: String,
    /// How the shared execution ran: `fabric` or `local`.
    pub mode: String,
    /// Binding state: `active` or `detached`.
    pub state: String,
}

/// Report of attaching one observer to the owner's execution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedRunReport {
    /// Observer request identity.
    pub request_id: String,
    /// Owner request identity whose execution is shared.
    pub owner_request_id: String,
    /// Equivalence key both requests matched on.
    pub equivalence_key: String,
    /// Shared run identity.
    pub fabric_run_id: String,
    /// How the shared execution ran: `fabric` or `local`.
    pub mode: String,
    /// Executions this observer avoided by sharing (1 per
    /// observer: its own start or local execution never ran).
    pub executions_avoided: u64,
    /// Whether this call replayed an existing active binding.
    pub replayed: bool,
}

/// Canonical equivalence tuple hashed by
/// [`validation_equivalence_key`]. Field order is the canonical
/// order; only content legs travel here, never per-request
/// labels.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EquivalenceTuple {
    source_key: String,
    account: String,
    source_id: String,
    task_id: String,
    incarnation: Option<String>,
    task_revision: String,
    criterion_hash: String,
    proto_revision: String,
    provider: String,
    route: String,
    destination: String,
    work_order_ref: Option<String>,
    pipeline_key: Option<String>,
    parameters: Option<Vec<String>>,
    reexecution: Option<String>,
    requester_subject: String,
    requester_kind: String,
    requester_account: Option<String>,
    effective_subject: String,
    effective_kind: String,
    effective_account: Option<String>,
    delegation_grant: Option<String>,
}

fn rendered_parameters(parameters: &[FabricRunParameter]) -> Vec<String> {
    let mut rendered: Vec<String> = parameters
        .iter()
        .map(|parameter| {
            format!(
                "{}={}",
                parameter.name,
                serde_json::to_string(&parameter.value).unwrap_or_default()
            )
        })
        .collect();
    rendered.sort();
    rendered
}

fn reexecution_wire(reexecution: FabricReexecution) -> &'static str {
    match reexecution {
        FabricReexecution::NotTolerated => "not_tolerated",
        FabricReexecution::Tolerated => "tolerated",
    }
}

/// Digest of a start-spec policy leg: pipeline, sorted rendered
/// parameters and re-execution tolerance (HDB-148). Display name
/// and job id are labels and never enter the digest. Persisted
/// on the journaled start attempt so `share_run` can contrast
/// the observer's spec against the spec actually executed.
fn executed_spec_digest(
    pipeline_key: &str,
    parameters: &[FabricRunParameter],
    reexecution: FabricReexecution,
) -> String {
    sha256_hex(
        &serde_json::to_vec(&(
            pipeline_key,
            rendered_parameters(parameters),
            reexecution_wire(reexecution),
        ))
        .unwrap_or_default(),
    )
}

fn start_spec_digest(spec: &FabricStartSpec) -> String {
    executed_spec_digest(&spec.pipeline_key, &spec.parameters, spec.reexecution)
}

/// Equivalence key for shared validation (HDB-148): the SHA-256
/// of the canonical tuple over source (service source key plus
/// task identity), revision (task revision, criterion identity
/// and pinned proto revision), policy (claim provider, route,
/// destination, linked work order and, when a Fabric start spec
/// is given, pipeline, sorted run parameters and re-execution
/// tolerance) and authorized identity (requester, effective
/// actor and the full canonical delegation grant: delegator,
/// executor, account, actions, resources and expiry, all
/// hashed, not only the grant id). Per-request labels deliberately
/// excluded — request id, issuance instant, delivery limits,
/// criterion index, display name and job id — so two agents
/// asking for the same validation derive the same key while any
/// content leg differing derives a different one. Pure: no
/// driver, no download, no execution.
#[must_use]
pub fn validation_equivalence_key(
    mapping: &FabricMapping,
    request: &ExecutionRequest,
    spec: Option<&FabricStartSpec>,
) -> String {
    let (pipeline_key, parameters, reexecution) = match spec {
        Some(spec) => (
            Some(spec.pipeline_key.clone()),
            Some(rendered_parameters(&spec.parameters)),
            Some(reexecution_wire(spec.reexecution).to_string()),
        ),
        None => (None, None, None),
    };
    let tuple = EquivalenceTuple {
        source_key: mapping.source_key.clone(),
        account: mapping.identity.account.clone(),
        source_id: mapping.identity.source_id.clone(),
        task_id: mapping.identity.task_id.clone(),
        incarnation: mapping.identity.incarnation.clone(),
        task_revision: mapping.task_revision.clone(),
        criterion_hash: mapping.criterion_hash.clone(),
        proto_revision: mapping.proto_revision.clone(),
        provider: request.provider.clone(),
        route: mapping.route.as_str().to_string(),
        destination: request.destination.clone(),
        work_order_ref: mapping
            .work_order_ref
            .as_ref()
            .map(|work_order| work_order.ref_id.clone()),
        pipeline_key,
        parameters,
        reexecution,
        requester_subject: mapping.requester.subject.clone(),
        requester_kind: mapping.requester.kind.clone(),
        requester_account: mapping.requester.account.clone(),
        effective_subject: mapping.effective_actor.subject.clone(),
        effective_kind: mapping.effective_actor.kind.clone(),
        effective_account: mapping.effective_actor.account.clone(),
        delegation_grant: mapping.delegation.as_ref().map(|grant| {
            let mut canonical = grant.clone();
            canonical.actions.sort();
            canonical.resources.sort();
            serde_json::to_string(&canonical).unwrap_or_default()
        }),
    };
    sha256_hex(&serde_json::to_vec(&tuple).unwrap_or_default())
}

fn mapping_key(request_id: &str) -> String {
    format!("fabric-map:{request_id}")
}

fn runlink_key(request_id: &str) -> String {
    format!("fabric-runlink:{request_id}")
}

fn fact_key(request_id: &str, identity: &FabricFactIdentity) -> String {
    format!(
        "fabric-fact:{request_id}:{}:{}",
        &sha256_hex(identity.stable_key().as_bytes())[..24],
        identity.sequence
    )
}

fn cursor_key(request_id: &str, version: u64) -> String {
    format!("fabric-cursor:{request_id}:{version}")
}

fn status_key(request_id: &str, version: u64) -> String {
    format!("fabric-status:{request_id}:{version}")
}

fn custody_key(request_id: &str, version: u64) -> String {
    format!("fabric-custody:{request_id}:{version}")
}

fn start_key(request_id: &str, version: u64) -> String {
    format!("fabric-start:{request_id}:{version}")
}

fn share_key(request_id: &str, version: u64) -> String {
    format!("fabric-share:{request_id}:{version}")
}

fn adapter_ref(request_id: &str) -> String {
    format!("fabric-adapter:{request_id}")
}

/// Durable Fabric adapter over one canonical source. Composes the
/// INT-01 [`ExecutionService`] for request reads; it writes no
/// task file and holds no task state.
pub struct FabricService {
    executions: Arc<ExecutionService>,
    store: Arc<dyn OperationStore>,
    source_key: String,
    lock: Mutex<()>,
}

impl FabricService {
    /// Builds the service over an execution service and the same
    /// journal store (one store, two composed services).
    pub fn new(
        executions: Arc<ExecutionService>,
        store: Arc<dyn OperationStore>,
    ) -> Result<Self, FabricServiceError> {
        let source_key = executions.source_key().to_string();
        Ok(Self {
            executions,
            store,
            source_key,
            lock: Mutex::new(()),
        })
    }

    /// Canonical source HRN this service writes under.
    #[must_use]
    pub fn source_key(&self) -> &str {
        &self.source_key
    }

    async fn record(
        &self,
        request_id: &str,
        kind: &str,
        key: String,
        payload: &[u8],
    ) -> Result<(), FabricServiceError> {
        let detail = String::from_utf8(payload.to_vec())
            .map_err(|_| FabricServiceError::Storage(OpStoreError::Backend("corrupt".into())))?;
        self.store
            .record_operational_receipt(OperationalReceiptInput {
                idempotency_key: key,
                source_key: self.source_key.clone(),
                ref_name: adapter_ref(request_id),
                kind: kind.to_string(),
                payload: payload.to_vec(),
                detail,
            })
            .await?;
        Ok(())
    }

    async fn read_receipt(
        &self,
        key: &str,
        kind: &str,
    ) -> Result<Option<String>, FabricServiceError> {
        let Some(stored) = self.store.operational_receipt(key).await? else {
            return Ok(None);
        };
        if stored.kind != kind
            || stored.source_key != self.source_key
            || stored.payload_hash != payload_hash(stored.detail.as_bytes())
        {
            return Err(FabricServiceError::Storage(OpStoreError::Backend(
                "stored fabric record is corrupt".to_string(),
            )));
        }
        Ok(Some(stored.detail))
    }

    async fn read_json<T>(&self, key: &str, kind: &str) -> Result<Option<T>, FabricServiceError>
    where
        T: serde::de::DeserializeOwned,
    {
        let Some(detail) = self.read_receipt(key, kind).await? else {
            return Ok(None);
        };
        let parsed: T = serde_json::from_str(&detail).map_err(|_| {
            FabricServiceError::Storage(OpStoreError::Backend(
                "stored fabric record is corrupt".to_string(),
            ))
        })?;
        Ok(Some(parsed))
    }

    async fn count_versions(
        &self,
        request_id: &str,
        kind: &str,
        key_for: fn(&str, u64) -> String,
    ) -> Result<u64, FabricServiceError> {
        let mut count = 0u64;
        loop {
            let next = count + 1;
            if self
                .read_receipt(&key_for(request_id, next), kind)
                .await?
                .is_some()
            {
                count = next;
            } else {
                return Ok(count);
            }
        }
    }

    /// Registers (or idempotently replays) Boards' mapping for one
    /// request actually issued through the INT-01 outbox. A request
    /// id with no issued request is `NotFound`: the adapter never
    /// invents a binding for work Boards never emitted.
    pub async fn register(&self, request_id: &str) -> Result<RegisterReport, FabricServiceError> {
        let _guard = self.lock.lock().await;
        self.register_locked(request_id).await
    }

    async fn register_locked(
        &self,
        request_id: &str,
    ) -> Result<RegisterReport, FabricServiceError> {
        let request = self
            .executions
            .read_request(request_id)
            .await?
            .ok_or(FabricServiceError::NotFound)?;
        let mapping = FabricMapping::for_request(&request, self.source_key.clone());
        mapping.validate()?;
        let key = mapping_key(request_id);
        let payload = mapping.canonical_json();
        if let Some(existing) = self.store.operational_receipt(&key).await? {
            let same = existing.kind == FABRIC_MAPPING_KIND
                && existing.source_key == self.source_key
                && existing.payload_hash == payload_hash(&payload)
                && existing.detail.as_bytes() == payload.as_slice();
            if !same {
                return Err(FabricServiceError::MappingConflict {
                    request_id: request_id.to_string(),
                });
            }
            let stored: FabricMapping = serde_json::from_str(&existing.detail).map_err(|_| {
                FabricServiceError::Storage(OpStoreError::Backend(
                    "stored fabric mapping is corrupt".to_string(),
                ))
            })?;
            return Ok(RegisterReport {
                mapping: stored,
                replayed: true,
            });
        }
        self.record(request_id, FABRIC_MAPPING_KIND, key, &payload)
            .await?;
        Ok(RegisterReport {
            mapping,
            replayed: false,
        })
    }

    /// Reads the stored mapping, when registered.
    pub async fn mapping(
        &self,
        request_id: &str,
    ) -> Result<Option<FabricMapping>, FabricServiceError> {
        self.read_json(&mapping_key(request_id), FABRIC_MAPPING_KIND)
            .await
    }

    /// Links (or replays) the Fabric run for one mapped request.
    /// `via` states how the link was established; the link itself
    /// is immutable once written.
    pub async fn link_run(
        &self,
        request_id: &str,
        fabric_run_id: &str,
        via: &str,
    ) -> Result<FabricRunLink, FabricServiceError> {
        let _guard = self.lock.lock().await;
        let mapping: FabricMapping = self
            .read_json(&mapping_key(request_id), FABRIC_MAPPING_KIND)
            .await?
            .ok_or(FabricServiceError::NotFound)?;
        FabricIdentity::fabric_run_id(fabric_run_id)?;
        let link = FabricRunLink {
            request_id: request_id.to_string(),
            fabric_run_id: fabric_run_id.to_string(),
            via: via.to_string(),
            command_id: mapping.command_id.clone(),
            correlation: mapping.correlation.clone(),
        };
        self.write_link_locked(&link).await?;
        Ok(link)
    }

    async fn write_link_locked(&self, link: &FabricRunLink) -> Result<(), FabricServiceError> {
        let key = runlink_key(&link.request_id);
        let payload = serde_json::to_vec(link).unwrap_or_default();
        if let Some(existing) = self.store.operational_receipt(&key).await? {
            let same = existing.kind == FABRIC_RUNLINK_KIND
                && existing.source_key == self.source_key
                && existing.detail.as_bytes() == payload.as_slice();
            if !same {
                return Err(FabricServiceError::RunLinkConflict {
                    request_id: link.request_id.clone(),
                });
            }
            return Ok(());
        }
        self.record(&link.request_id, FABRIC_RUNLINK_KIND, key, &payload)
            .await
    }

    /// Reads the run link, when one was established.
    pub async fn run_link(
        &self,
        request_id: &str,
    ) -> Result<Option<FabricRunLink>, FabricServiceError> {
        self.read_json(&runlink_key(request_id), FABRIC_RUNLINK_KIND)
            .await
    }

    async fn require_link(&self, request_id: &str) -> Result<FabricRunLink, FabricServiceError> {
        self.run_link(request_id)
            .await?
            .ok_or(FabricServiceError::NoRunLinked)
    }

    async fn latest_cursor(
        &self,
        request_id: &str,
    ) -> Result<FabricCursorLedger, FabricServiceError> {
        let count = self
            .count_versions(request_id, FABRIC_CURSOR_KIND, cursor_key)
            .await?;
        if count == 0 {
            return Ok(FabricCursorLedger::new(request_id));
        }
        let ledger: FabricCursorLedger = self
            .read_json(&cursor_key(request_id, count), FABRIC_CURSOR_KIND)
            .await?
            .ok_or(FabricServiceError::Storage(OpStoreError::Backend(
                "fabric cursor vanished".to_string(),
            )))?;
        Ok(ledger)
    }

    async fn latest_status(
        &self,
        request_id: &str,
    ) -> Result<Option<FabricRunStatusSnapshot>, FabricServiceError> {
        let count = self
            .count_versions(request_id, FABRIC_STATUS_KIND, status_key)
            .await?;
        if count == 0 {
            return Ok(None);
        }
        self.read_json(&status_key(request_id, count), FABRIC_STATUS_KIND)
            .await
    }

    async fn latest_custody(
        &self,
        request_id: &str,
    ) -> Result<Option<FabricCustodySnapshot>, FabricServiceError> {
        let count = self
            .count_versions(request_id, FABRIC_CUSTODY_KIND, custody_key)
            .await?;
        if count == 0 {
            return Ok(None);
        }
        self.read_json(&custody_key(request_id, count), FABRIC_CUSTODY_KIND)
            .await
    }

    async fn ensure_mapping(&self, request_id: &str) -> Result<FabricMapping, FabricServiceError> {
        if let Some(mapping) = self.mapping(request_id).await? {
            return Ok(mapping);
        }
        Ok(self.register_locked(request_id).await?.mapping)
    }

    /// Evaluates the start guards (Factory route, configured
    /// endpoint, current authorization, in that order) without
    /// touching any driver. Callers that must create a transport
    /// run this first, so a guard refusal is reported as the
    /// real cause instead of a transport not-run (AC6).
    pub async fn check_start_guards(
        &self,
        request_id: &str,
        authorization: &FabricStartAuthorization,
        spec: &FabricStartSpec,
    ) -> Result<(), FabricServiceError> {
        let _guard = self.lock.lock().await;
        let mapping = self.ensure_mapping(request_id).await?;
        build_start_run_request(&mapping, authorization, spec.clone())?;
        Ok(())
    }

    /// Starts one run for a mapped request — the only path here
    /// that can start anything (AC6). The route/endpoint/
    /// authorization guards run before the driver is touched, the
    /// tolerated form goes to its own RPC, an accepted reply links
    /// the Fabric-assigned run, and every attempt is journaled.
    /// A Factory-route request is refused before any driver call:
    /// work already sent to Factory is observed, never re-started.
    pub async fn start_run(
        &self,
        request_id: &str,
        authorization: &FabricStartAuthorization,
        spec: FabricStartSpec,
        driver: &dyn FabricDriver,
    ) -> Result<StartReport, FabricServiceError> {
        let _guard = self.lock.lock().await;
        let mapping = self.ensure_mapping(request_id).await?;
        let built = build_start_run_request(&mapping, authorization, spec)?;
        let rpc = built.rpc_name().to_string();
        let reply = match built.reexecution {
            hodei_boards_core::FabricReexecution::NotTolerated => driver.start_run(&built).await?,
            hodei_boards_core::FabricReexecution::Tolerated => {
                driver.start_reexecutable_run(&built).await?
            }
        };
        let (accepted_run_id, rejected) = match &reply {
            FabricCommandReply::Accepted(accepted_run_id) => {
                FabricIdentity::fabric_run_id(accepted_run_id)?;
                (Some(accepted_run_id.clone()), None)
            }
            FabricCommandReply::Rejected(rejection) => (None, Some(rejection.clone())),
        };
        let attempt = FabricStartAttempt {
            request_id: request_id.to_string(),
            rpc: rpc.clone(),
            command_id: built.command_id.clone(),
            correlation: built.correlation.clone().unwrap_or_default(),
            accepted_run_id: accepted_run_id.clone(),
            rejected_kind: rejected.as_ref().map(|body| body.kind.clone()),
            spec_hash: executed_spec_digest(
                &built.pipeline_key,
                &built.parameters,
                built.reexecution,
            ),
        };
        let version = self
            .count_versions(request_id, FABRIC_START_KIND, start_key)
            .await?
            + 1;
        self.record(
            request_id,
            FABRIC_START_KIND,
            start_key(request_id, version),
            &serde_json::to_vec(&attempt).unwrap_or_default(),
        )
        .await?;
        let mut linked = false;
        if let Some(run_id) = &accepted_run_id {
            let link = FabricRunLink {
                request_id: request_id.to_string(),
                fabric_run_id: run_id.clone(),
                via: "start-run".to_string(),
                command_id: mapping.command_id.clone(),
                correlation: mapping.correlation.clone(),
            };
            self.write_link_locked(&link).await?;
            linked = true;
        }
        Ok(StartReport {
            request_id: request_id.to_string(),
            rpc,
            command_id: built.command_id,
            correlation: built.correlation.unwrap_or_default(),
            accepted_run_id,
            rejected,
            linked,
        })
    }

    /// Observes one page for the linked run, resuming from the
    /// persisted cursor. A typed refusal is reported and advances
    /// nothing. A page is validated and ingested whole: newly seen
    /// facts are recorded first, then the new cursor version, so a
    /// crash between them replays as duplicates, never as loss.
    /// This method holds no start capability (AC6).
    pub async fn observe_page(
        &self,
        request_id: &str,
        driver: &dyn FabricDriver,
        limit: i32,
    ) -> Result<ObserveReport, FabricServiceError> {
        let _guard = self.lock.lock().await;
        let link = self.require_link(request_id).await?;
        let ledger = self.latest_cursor(request_id).await?;
        let status = self.latest_status(request_id).await?;
        let token = ledger.next_page_token.clone();
        let reply = driver
            .observe_run(&link.fabric_run_id, token.as_deref(), limit)
            .await?;
        match reply {
            FabricObserveReply::Refused(refusal) => Ok(ObserveReport {
                status: "refused".to_string(),
                refusal_tag: Some(refusal.tag().to_string()),
                new_facts: 0,
                duplicates: ledger.duplicates_skipped,
                coverage: ledger.coverage(status.as_ref()),
                cursor_token: ledger.next_page_token.clone(),
                pages_ingested: ledger.pages_ingested,
            }),
            FabricObserveReply::Page(page) => {
                let pending = ledger.pending_identities(&page);
                let mut trial = ledger.clone();
                let report = trial.ingest_page(&page, Some(&link.fabric_run_id))?;
                for identity in &pending {
                    let fact = page
                        .facts
                        .iter()
                        .find(|fact| &fact.envelope.identity() == identity)
                        .expect("pending identity came from this page");
                    self.record(
                        request_id,
                        FABRIC_FACT_KIND,
                        fact_key(request_id, identity),
                        &serde_json::to_vec(fact).unwrap_or_default(),
                    )
                    .await?;
                }
                let version = ledger.pages_ingested + 1;
                self.record(
                    request_id,
                    FABRIC_CURSOR_KIND,
                    cursor_key(request_id, version),
                    &serde_json::to_vec(&trial).unwrap_or_default(),
                )
                .await?;
                Ok(ObserveReport {
                    status: "page".to_string(),
                    refusal_tag: None,
                    new_facts: report.new_identities.len(),
                    duplicates: report.duplicate_count,
                    coverage: trial.coverage(status.as_ref()),
                    cursor_token: trial.next_page_token.clone(),
                    pages_ingested: trial.pages_ingested,
                })
            }
        }
    }

    /// Observes pages until the stream completes, the server holds
    /// the cursor still (no token), a refusal stops the loop, or
    /// `max_pages` is reached — in which case coverage stays
    /// partial and says so (AC2). The bound is the caller's loop
    /// guard; the cursor is durable between calls and processes.
    pub async fn observe_all(
        &self,
        request_id: &str,
        driver: &dyn FabricDriver,
        limit: i32,
        max_pages: u64,
    ) -> Result<ObserveAllReport, FabricServiceError> {
        let mut pages = Vec::new();
        let mut coverage = self.projection(request_id).await?.coverage;
        while (pages.len() as u64) < max_pages {
            let report = self.observe_page(request_id, driver, limit).await?;
            coverage = report.coverage.clone();
            let done = report.status == "refused"
                || report.coverage.complete
                || (report.cursor_token.is_none() && report.pages_ingested > 0);
            pages.push(report);
            if done {
                break;
            }
        }
        Ok(ObserveAllReport { pages, coverage })
    }

    /// Refreshes the conditional status snapshot for the linked
    /// run: sends the held revision, stores a fresh snapshot as a
    /// new version, and reports `unchanged`/`refused` distinctly.
    pub async fn refresh_status(
        &self,
        request_id: &str,
        driver: &dyn FabricDriver,
    ) -> Result<StatusReport, FabricServiceError> {
        let _guard = self.lock.lock().await;
        let link = self.require_link(request_id).await?;
        let held = self.latest_status(request_id).await?;
        let reply = driver
            .get_run_status(
                &link.fabric_run_id,
                held.as_ref().map(|snapshot| snapshot.revision.as_str()),
            )
            .await?;
        match reply {
            FabricRunStatusReply::Snapshot(snapshot) => {
                snapshot.validate()?;
                if snapshot.run_id != link.fabric_run_id {
                    return Err(FabricServiceError::ForeignRun);
                }
                let version = self
                    .count_versions(request_id, FABRIC_STATUS_KIND, status_key)
                    .await?
                    + 1;
                self.record(
                    request_id,
                    FABRIC_STATUS_KIND,
                    status_key(request_id, version),
                    &serde_json::to_vec(&snapshot).unwrap_or_default(),
                )
                .await?;
                Ok(StatusReport {
                    state: "snapshot".to_string(),
                    revision: Some(snapshot.revision),
                    reason: None,
                })
            }
            FabricRunStatusReply::Unchanged => Ok(StatusReport {
                state: "unchanged".to_string(),
                revision: held.map(|snapshot| snapshot.revision),
                reason: None,
            }),
            FabricRunStatusReply::Refused { reason } => Ok(StatusReport {
                state: "refused".to_string(),
                revision: held.map(|snapshot| snapshot.revision),
                reason: Some(reason),
            }),
        }
    }

    /// Consults the custody capability once and journals the
    /// snapshot metadata. No snapshot (capability absent) is
    /// reported as such and journals nothing; bytes are never
    /// downloaded to list publications (AC4).
    pub async fn refresh_custody(
        &self,
        request_id: &str,
        driver: &dyn FabricDriver,
    ) -> Result<CustodyReport, FabricServiceError> {
        let _guard = self.lock.lock().await;
        let link = self.require_link(request_id).await?;
        match driver.read_custody(&link.fabric_run_id).await? {
            None => Ok(CustodyReport {
                capability_available: false,
                sealed_count: 0,
                takes_more: false,
                expired: false,
            }),
            Some(snapshot) => {
                let version = self
                    .count_versions(request_id, FABRIC_CUSTODY_KIND, custody_key)
                    .await?
                    + 1;
                self.record(
                    request_id,
                    FABRIC_CUSTODY_KIND,
                    custody_key(request_id, version),
                    &serde_json::to_vec(&snapshot).unwrap_or_default(),
                )
                .await?;
                Ok(CustodyReport {
                    capability_available: true,
                    sealed_count: snapshot.sealed.len(),
                    takes_more: snapshot.takes_more,
                    expired: snapshot.expired,
                })
            }
        }
    }

    /// Builds the projection from stored state only: mapping,
    /// link, sorted facts, coverage, held status/custody,
    /// publications assessed against held custody, their AG-03
    /// evidence records, and start attempts.
    pub async fn projection(
        &self,
        request_id: &str,
    ) -> Result<FabricProjection, FabricServiceError> {
        let mapping = self
            .mapping(request_id)
            .await?
            .ok_or(FabricServiceError::NotFound)?;
        // Shared-validation pilot (HDB-148): an active share
        // resolves the data legs (link, cursor, facts, status,
        // custody, attempts) to the owner; the mapping stays the
        // observer's own. No share: every leg is the caller's.
        let active_share = self
            .latest_share(request_id)
            .await?
            .filter(|share| share.state == "active");
        let data_id = active_share
            .as_ref()
            .map(|share| share.owner_request_id.clone())
            .unwrap_or_else(|| request_id.to_string());
        let link = self.run_link(&data_id).await?;
        let ledger = self.latest_cursor(&data_id).await?;
        let status = self.latest_status(&data_id).await?;
        let custody = self.latest_custody(&data_id).await?;
        let mut facts = Vec::new();
        for identity in &ledger.fact_identities {
            let fact: FabricProjectionFact = self
                .read_json(&fact_key(&data_id, identity), FABRIC_FACT_KIND)
                .await?
                .ok_or(FabricServiceError::Storage(OpStoreError::Backend(
                    "fabric fact record missing".to_string(),
                )))?;
            facts.push(fact);
        }
        facts.sort_by(|left, right| {
            (
                left.envelope.sequence,
                left.envelope.identity().origin_key.clone(),
            )
                .cmp(&(
                    right.envelope.sequence,
                    right.envelope.identity().origin_key.clone(),
                ))
        });
        let fabric_run_id = match &active_share {
            Some(share) => Some(share.fabric_run_id.clone()),
            None => link
                .as_ref()
                .map(|link| link.fabric_run_id.clone())
                .or_else(|| ledger.fabric_run_id.clone()),
        };
        let mut publications = Vec::new();
        let mut publication_evidence = Vec::new();
        if let Some(run_id) = &fabric_run_id {
            for fact in facts
                .iter()
                .filter(|fact| fact.fact_kind == "report_published")
            {
                let assessed = assess_publication(fact, custody.as_ref())?;
                publication_evidence.push(assessed.to_evidence_record(
                    run_id,
                    &mapping.identity.task_id,
                    Some(mapping.identity.source_id.clone()),
                    Some(mapping.task_revision.clone()),
                    &mapping.criterion_hash,
                    &mapping.criterion_text,
                    fact.envelope.observed_at_unix.unwrap_or(0),
                ));
                publications.push(assessed);
            }
        }
        let attempts_count = self
            .count_versions(&data_id, FABRIC_START_KIND, start_key)
            .await?;
        let mut start_attempts = Vec::new();
        for version in 1..=attempts_count {
            if let Some(attempt) = self
                .read_json(&start_key(&data_id, version), FABRIC_START_KIND)
                .await?
            {
                start_attempts.push(attempt);
            }
        }
        Ok(FabricProjection {
            coverage: ledger.coverage(status.as_ref()),
            publications,
            publication_evidence,
            start_attempts,
            fabric_run_id,
            run_link_via: match &active_share {
                Some(_) => Some("shared".to_string()),
                None => link.map(|link| link.via),
            },
            cursor_token: ledger.next_page_token,
            pages_ingested: ledger.pages_ingested,
            facts,
            status,
            custody,
            mapping,
            proto_revision: FABRIC_PROTO_REVISION.to_string(),
            live_fabric_interop: "not-run",
        })
    }

    /// Builds the criterion trace of one mapped request from
    /// stored state only (HDB-94). No driver is consulted and
    /// no artifact byte is downloaded: the confirmed commit,
    /// current revisions and rewrites arrive as references in
    /// `context`. The trace never accepts the task.
    pub async fn trace(
        &self,
        request_id: &str,
        context: &FabricTraceContext,
    ) -> Result<FabricCriterionTrace, FabricServiceError> {
        build_fabric_trace(&self.projection(request_id).await?, context)
    }

    async fn latest_share(
        &self,
        request_id: &str,
    ) -> Result<Option<FabricShare>, FabricServiceError> {
        let count = self
            .count_versions(request_id, FABRIC_SHARE_KIND, share_key)
            .await?;
        if count == 0 {
            return Ok(None);
        }
        self.read_json(&share_key(request_id, count), FABRIC_SHARE_KIND)
            .await
    }

    /// Equivalence gate for sharing (HDB-148); caller holds the
    /// lock. Both mappings are ensured and both keys computed
    /// before any execution is considered, so a mismatch refuses
    /// with `NotEquivalent` and no work has run.
    async fn equivalence_pair(
        &self,
        observer_request_id: &str,
        owner_request_id: &str,
        spec: Option<&FabricStartSpec>,
    ) -> Result<(String, ExecutionRequest), FabricServiceError> {
        if observer_request_id == owner_request_id {
            return Err(FabricServiceError::ShareConflict {
                request_id: observer_request_id.to_string(),
            });
        }
        let observer_mapping = self.ensure_mapping(observer_request_id).await?;
        let owner_mapping = self.ensure_mapping(owner_request_id).await?;
        let observer_request = self
            .executions
            .read_request(observer_request_id)
            .await?
            .ok_or(FabricServiceError::NotFound)?;
        let owner_request = self
            .executions
            .read_request(owner_request_id)
            .await?
            .ok_or(FabricServiceError::NotFound)?;
        let observer_key = validation_equivalence_key(&observer_mapping, &observer_request, spec);
        let owner_key = validation_equivalence_key(&owner_mapping, &owner_request, spec);
        if observer_key != owner_key {
            return Err(FabricServiceError::NotEquivalent {
                observer_request_id: observer_request_id.to_string(),
                owner_request_id: owner_request_id.to_string(),
            });
        }
        Ok((owner_key, owner_request))
    }

    /// Digest of the spec actually executed for one linked run:
    /// every accepted start attempt naming that run must agree
    /// on one digest. A retry with the same spec replays the
    /// same digest, so legitimate retries still contrast;
    /// distinct accepted digests for one run are contradictory
    /// evidence (for example a second start under another
    /// pipeline answered with the first admitted run) and fail
    /// closed to `None`, so no observer shares through poisoned
    /// evidence. An accepted attempt naming the run with an
    /// EMPTY digest (the pre-pilot legacy shape) poisons the
    /// same way: it may have executed under another pipeline,
    /// so contrast is impossible even beside a valid digest.
    /// `None` also when no Boards start admitted the run
    /// (observed link or only legacy attempts).
    async fn executed_spec_hash(
        &self,
        request_id: &str,
        fabric_run_id: &str,
    ) -> Result<Option<String>, FabricServiceError> {
        let count = self
            .count_versions(request_id, FABRIC_START_KIND, start_key)
            .await?;
        let mut digests: BTreeSet<String> = BTreeSet::new();
        let mut poisoned = false;
        for version in 1..=count {
            if let Some(attempt) = self
                .read_json::<FabricStartAttempt>(&start_key(request_id, version), FABRIC_START_KIND)
                .await?
            {
                if attempt.accepted_run_id.as_deref() == Some(fabric_run_id) {
                    if attempt.spec_hash.is_empty() {
                        poisoned = true;
                    } else {
                        digests.insert(attempt.spec_hash);
                    }
                }
            }
        }
        if !poisoned && digests.len() == 1 {
            Ok(digests.into_iter().next())
        } else {
            Ok(None)
        }
    }

    /// Journals an active share binding, or replays the identical
    /// active one; caller holds the lock.
    async fn attach_share(
        &self,
        share: FabricShare,
    ) -> Result<SharedRunReport, FabricServiceError> {
        let mut replayed = false;
        if let Some(existing) = self.latest_share(&share.request_id).await? {
            if existing.state == "active" {
                if existing == share {
                    replayed = true;
                } else {
                    return Err(FabricServiceError::ShareConflict {
                        request_id: share.request_id.clone(),
                    });
                }
            }
        }
        if !replayed {
            let version = self
                .count_versions(&share.request_id, FABRIC_SHARE_KIND, share_key)
                .await?
                + 1;
            self.record(
                &share.request_id,
                FABRIC_SHARE_KIND,
                share_key(&share.request_id, version),
                &serde_json::to_vec(&share).unwrap_or_default(),
            )
            .await?;
        }
        Ok(SharedRunReport {
            request_id: share.request_id,
            owner_request_id: share.owner_request_id,
            equivalence_key: share.equivalence_key,
            fabric_run_id: share.fabric_run_id,
            mode: share.mode,
            executions_avoided: 1,
            replayed,
        })
    }

    /// Equivalence key of one issued request under a Fabric start
    /// spec (HDB-148), for callers to compare before sharing.
    pub async fn validation_key(
        &self,
        request_id: &str,
        spec: &FabricStartSpec,
    ) -> Result<String, FabricServiceError> {
        let _guard = self.lock.lock().await;
        let mapping = self.ensure_mapping(request_id).await?;
        let request = self
            .executions
            .read_request(request_id)
            .await?
            .ok_or(FabricServiceError::NotFound)?;
        Ok(validation_equivalence_key(&mapping, &request, Some(spec)))
    }

    /// Attaches an equivalent observer to the owner's already
    /// linked Fabric run (HDB-148 pilot): one execution, observed
    /// by both requests through their stored projections. The
    /// observer starts nothing and observes no page itself; its
    /// projection and trace read the owner's journaled facts,
    /// status and custody under its own mapping. A key mismatch
    /// is `NotEquivalent` before any binding is written, an owner
    /// with no linked run is `NoRunLinked`, and the observer spec
    /// must digest-match the spec persisted on the owner's
    /// accepted start attempts: a run admitted elsewhere (no
    /// executed spec to contrast), under a different pipeline,
    /// parameters or tolerance, or with contradictory accepted
    /// digests for the same run, refuses as `NotEquivalent` too
    /// (fail-closed B2 residual: poisoned evidence shares with
    /// nobody, while same-spec retries keep sharing).
    /// A locally executed owner link (`via="local-shared"`) is
    /// refused here as well: local sharing goes through
    /// [`FabricService::run_local_shared`], never relabelled.
    pub async fn share_run(
        &self,
        observer_request_id: &str,
        owner_request_id: &str,
        spec: &FabricStartSpec,
    ) -> Result<SharedRunReport, FabricServiceError> {
        let _guard = self.lock.lock().await;
        let (key, _) = self
            .equivalence_pair(observer_request_id, owner_request_id, Some(spec))
            .await?;
        let link = self.require_link(owner_request_id).await?;
        let not_equivalent = || FabricServiceError::NotEquivalent {
            observer_request_id: observer_request_id.to_string(),
            owner_request_id: owner_request_id.to_string(),
        };
        if link.via == "local-shared" {
            return Err(not_equivalent());
        }
        let executed = self
            .executed_spec_hash(owner_request_id, &link.fabric_run_id)
            .await?;
        if executed.as_deref() != Some(start_spec_digest(spec).as_str()) {
            return Err(not_equivalent());
        }
        self.attach_share(FabricShare {
            request_id: observer_request_id.to_string(),
            owner_request_id: owner_request_id.to_string(),
            equivalence_key: key,
            fabric_run_id: link.fabric_run_id,
            mode: "fabric".to_string(),
            state: "active".to_string(),
        })
        .await
    }

    /// Local mode of the shared-validation pilot (HDB-148): with
    /// no Fabric endpoint, the owner request executes once
    /// through the in-process reference executor and equivalent
    /// observers attach to that single local run instead of
    /// executing again. The first attach consumes the owner
    /// exactly once; later observers reuse the journaled local
    /// link (`via="local-shared"`) without touching the executor,
    /// and each report counts the one execution its observer
    /// avoided. No network service is involved and local
    /// autonomy is preserved: without sharing, each request
    /// still executes on its own.
    pub async fn run_local_shared(
        &self,
        observer_request_id: &str,
        owner_request_id: &str,
        executor: &mut ReferenceExecutor,
        delegator_may: bool,
        now_unix: i64,
    ) -> Result<SharedRunReport, FabricServiceError> {
        let _guard = self.lock.lock().await;
        let (key, owner_request) = self
            .equivalence_pair(observer_request_id, owner_request_id, None)
            .await?;
        let fabric_run_id = match self.run_link(owner_request_id).await? {
            Some(link) if link.via == "local-shared" => link.fabric_run_id,
            Some(_) => {
                return Err(FabricServiceError::ShareConflict {
                    request_id: owner_request_id.to_string(),
                });
            }
            None => {
                let receipts = executor.consume(&owner_request, delegator_may, 1, now_unix);
                let Some(run_ref) = receipts.iter().find_map(|receipt| receipt.run_ref.clone())
                else {
                    return Err(FabricServiceError::LocalRejected {
                        request_id: owner_request_id.to_string(),
                    });
                };
                FabricIdentity::fabric_run_id(run_ref.run_id.clone())?;
                let owner_mapping = self.ensure_mapping(owner_request_id).await?;
                let link = FabricRunLink {
                    request_id: owner_request_id.to_string(),
                    fabric_run_id: run_ref.run_id,
                    via: "local-shared".to_string(),
                    command_id: owner_mapping.command_id,
                    correlation: owner_mapping.correlation,
                };
                self.write_link_locked(&link).await?;
                link.fabric_run_id
            }
        };
        self.attach_share(FabricShare {
            request_id: observer_request_id.to_string(),
            owner_request_id: owner_request_id.to_string(),
            equivalence_key: key,
            fabric_run_id,
            mode: "local".to_string(),
            state: "active".to_string(),
        })
        .await
    }

    /// Cancels one observer's share (HDB-148): journals a
    /// `detached` version of its binding so its projection stops
    /// resolving to the owner. The journal is insert-only, so
    /// history is preserved; the owner's run and receipts and
    /// every other observer's binding are untouched, and
    /// detaching twice replays the detached binding.
    pub async fn detach_share(&self, request_id: &str) -> Result<FabricShare, FabricServiceError> {
        let _guard = self.lock.lock().await;
        let latest = self
            .latest_share(request_id)
            .await?
            .ok_or(FabricServiceError::NotFound)?;
        if latest.state == "detached" {
            return Ok(latest);
        }
        let mut detached = latest;
        detached.state = "detached".to_string();
        let version = self
            .count_versions(request_id, FABRIC_SHARE_KIND, share_key)
            .await?
            + 1;
        self.record(
            request_id,
            FABRIC_SHARE_KIND,
            share_key(request_id, version),
            &serde_json::to_vec(&detached).unwrap_or_default(),
        )
        .await?;
        Ok(detached)
    }
}

fn clean_commit(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 2048
        && !value
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
}

fn push_unique(values: &mut Vec<String>, value: String) {
    if !values.contains(&value) {
        values.push(value);
    }
}

/// Selected confirmed-push leg: commit, remote ref and state.
struct ConfirmedLeg {
    commit: Option<String>,
    remote_ref: Option<String>,
    state: Option<String>,
}

fn confirmed_leg(
    push: Option<&PushPublication>,
    task_id: &str,
    diagnostics: &mut Vec<String>,
) -> ConfirmedLeg {
    let empty = ConfirmedLeg {
        commit: None,
        remote_ref: None,
        state: None,
    };
    let Some(push) = push else {
        return empty;
    };
    diagnostics.extend(push.diagnostics.iter().cloned());
    if let Some(bound_task) = &push.task_id {
        if bound_task != task_id {
            diagnostics.push("confirmed-push-foreign-task".to_string());
            return empty;
        }
    }
    let confirmed: Vec<&hodei_boards_core::PushRefPublication> = push
        .refs
        .iter()
        .filter(|record| {
            matches!(
                record.state,
                PushRefState::Confirmed | PushRefState::Integrated
            )
        })
        .collect();
    if confirmed.is_empty() {
        diagnostics.push("no-confirmed-push-ref".to_string());
        return empty;
    }
    let commits: BTreeSet<&str> = confirmed
        .iter()
        .map(|record| record.expected_commit.as_str())
        .collect();
    if commits.len() != 1 {
        diagnostics.push(format!("confirmed-push-ambiguous:{}", commits.len()));
        return empty;
    }
    let commit = commits.into_iter().next().unwrap_or_default().to_string();
    if !clean_commit(&commit) {
        diagnostics.push("confirmed-commit-invalid".to_string());
        return empty;
    }
    let mut selected: Vec<&hodei_boards_core::PushRefPublication> = confirmed
        .into_iter()
        .filter(|record| record.expected_commit == commit)
        .collect();
    selected.sort_by(|left, right| left.remote_ref.cmp(&right.remote_ref));
    let Some(record) = selected.first() else {
        return empty;
    };
    diagnostics.extend(record.diagnostics.iter().cloned());
    ConfirmedLeg {
        commit: Some(commit),
        remote_ref: Some((*record).remote_ref.clone()),
        state: Some(record.state.as_str().to_string()),
    }
}

fn superseded_terminal(confirmed_commit: Option<&str>, rewrites: &[RewritePair]) -> Option<String> {
    let commit = confirmed_commit?;
    if rewrites.is_empty() {
        return None;
    }
    match rewrite_terminal(commit, rewrites) {
        Some(terminal) if terminal != commit => Some(terminal),
        _ => None,
    }
}

/// Blocking reasons a trace with these legs does not speak for
/// the current revision under `context`. Shared by trace
/// construction and by the repeat view, which re-evaluates
/// traces built under an older context against the new one.
#[allow(clippy::too_many_arguments)]
fn trace_blocking_reasons(
    task_revision: &str,
    confirmed_commit: Option<&str>,
    fabric_run_id: Option<&str>,
    publications: &[FabricTracePublication],
    execution_state: Option<&str>,
    context: &FabricTraceContext,
) -> Vec<String> {
    let mut reasons = Vec::new();
    if let Some(current) = &context.current_task_revision {
        if current != task_revision {
            reasons.push("stale-task-revision".to_string());
        }
    }
    if let Some(current) = &context.current_code_revision {
        match confirmed_commit {
            None => reasons.push("missing-confirmed-commit".to_string()),
            Some(commit) if commit != current.as_str() => {
                reasons.push("stale-code-revision".to_string());
            }
            Some(_) => {}
        }
    }
    if let Some(commit) = confirmed_commit {
        if !context.rewrites.is_empty() {
            match rewrite_terminal(commit, &context.rewrites) {
                Some(terminal) if terminal != commit => {
                    reasons.push(format!("superseded-by-rewrite:{terminal}"));
                }
                Some(_) => {}
                None => reasons.push("rewrite-resolution-unknown".to_string()),
            }
        }
    }
    if fabric_run_id.is_none() {
        reasons.push("no-run-linked".to_string());
    }
    if publications.is_empty() {
        reasons.push("no-artifact-reference".to_string());
    }
    if let Some(state) = execution_state {
        if state.eq_ignore_ascii_case("failed") {
            push_unique(&mut reasons, format!("execution-failed:{state}"));
        }
    }
    for publication in publications {
        if publication.outcome == "failed" {
            let reason = publication
                .reason
                .clone()
                .unwrap_or_else(|| publication.name.clone());
            push_unique(
                &mut reasons,
                format!("execution-failed:{}:{reason}", publication.name),
            );
        }
    }
    reasons
}

/// Composes one criterion trace from a stored Fabric
/// projection and caller-supplied revision references
/// (HDB-94). Pure: no driver, no download, no pipeline run.
/// A projection whose publications and evidence records do
/// not pair up, whose facts name a foreign run, or whose
/// mapping fails validation is refused with a typed error,
/// never a partial trace dressed as evidence.
pub fn build_fabric_trace(
    projection: &FabricProjection,
    context: &FabricTraceContext,
) -> Result<FabricCriterionTrace, FabricServiceError> {
    projection.mapping.validate()?;
    if projection.publications.len() != projection.publication_evidence.len() {
        return Err(FabricServiceError::Storage(OpStoreError::Backend(
            "fabric projection publications/evidence mismatch".to_string(),
        )));
    }
    if let Some(run_id) = &projection.fabric_run_id {
        if projection
            .facts
            .iter()
            .any(|fact| &fact.envelope.run_id != run_id)
        {
            return Err(FabricServiceError::ForeignRun);
        }
    }
    let mapping = &projection.mapping;
    let mut diagnostics = Vec::new();
    let leg = confirmed_leg(
        context.confirmed_push.as_ref(),
        &mapping.identity.task_id,
        &mut diagnostics,
    );
    diagnostics.extend(projection.coverage.reasons.iter().cloned());
    for attempt in &projection.start_attempts {
        if let Some(kind) = &attempt.rejected_kind {
            diagnostics.push(format!("start-rejected:{kind}"));
        }
    }
    if let Some(state) = projection
        .status
        .as_ref()
        .map(|status| status.state.as_str())
    {
        if state.eq_ignore_ascii_case("failed") {
            diagnostics.push(format!("execution-state:{state}"));
        }
    }
    let mut publications = Vec::new();
    for (reference, record) in projection
        .publications
        .iter()
        .zip(projection.publication_evidence.iter())
    {
        diagnostics.extend(reference.limitations.iter().cloned());
        if let Some(reason) = &reference.reason {
            diagnostics.push(reason.clone());
        }
        let mut evidence_record = record.clone();
        if let Some(commit) = &leg.commit {
            evidence_record.code_revision = Some(commit.clone());
        }
        publications.push(FabricTracePublication {
            name: reference.name.clone(),
            outcome: reference.outcome.as_str().to_string(),
            availability: reference.availability.as_str().to_string(),
            publication_id: reference
                .publication_id
                .as_ref()
                .map(|identity| identity.value.clone()),
            reason: reference.reason.clone(),
            members: reference
                .members
                .iter()
                .map(|member| FabricTraceMember {
                    rel_path: member.rel_path.clone(),
                    sha256: member.sha256.value.clone(),
                    size_bytes: member.size_bytes,
                })
                .collect(),
            evidence_record,
            accredits_criterion: reference.accredits_criterion,
        });
    }
    let reasons = trace_blocking_reasons(
        &mapping.task_revision,
        leg.commit.as_deref(),
        projection.fabric_run_id.as_deref(),
        &publications,
        projection
            .status
            .as_ref()
            .map(|status| status.state.as_str()),
        context,
    );
    Ok(FabricCriterionTrace {
        task_id: mapping.identity.task_id.clone(),
        criterion_hash: mapping.criterion_hash.clone(),
        criterion_text: mapping.criterion_text.clone(),
        task_revision: mapping.task_revision.clone(),
        superseded_by: superseded_terminal(leg.commit.as_deref(), &context.rewrites),
        confirmed_commit: leg.commit,
        confirmed_ref: leg.remote_ref,
        push_state: leg.state,
        request_id: mapping.request_id.clone(),
        fabric_run_id: projection.fabric_run_id.clone(),
        execution_state: projection
            .status
            .as_ref()
            .map(|status| status.state.clone()),
        status_revision: projection
            .status
            .as_ref()
            .map(|status| status.revision.clone()),
        speaks_for_current_revision: reasons.is_empty(),
        reasons,
        publications,
        diagnostics,
        accredits_criterion: false,
        task_accepted: false,
        acceptance_note: "fabric-result-never-accepts; acceptance is a Boards criterion decision"
            .to_string(),
    })
}

fn trace_sort_key(trace: &FabricCriterionTrace) -> (String, String, String, String) {
    (
        trace.request_id.clone(),
        trace.fabric_run_id.clone().unwrap_or_default(),
        trace.task_revision.clone(),
        trace.confirmed_commit.clone().unwrap_or_default(),
    )
}

/// Re-evaluates one trace under `context`, refreshing its
/// blocking reasons, rewrite supersession and currency flag.
/// Diagnostics and references are preserved verbatim.
fn refresh_trace(
    trace: &FabricCriterionTrace,
    context: &FabricTraceContext,
) -> FabricCriterionTrace {
    let mut refreshed = trace.clone();
    refreshed.reasons = trace_blocking_reasons(
        &refreshed.task_revision,
        refreshed.confirmed_commit.as_deref(),
        refreshed.fabric_run_id.as_deref(),
        &refreshed.publications,
        refreshed.execution_state.as_deref(),
        context,
    );
    refreshed.superseded_by =
        superseded_terminal(refreshed.confirmed_commit.as_deref(), &context.rewrites);
    refreshed.speaks_for_current_revision = refreshed.reasons.is_empty();
    refreshed
}

/// Selects, per criterion, the trace speaking for the current
/// revision under `context` and names what must be repeated
/// when none does (HDB-94). Pure over the supplied traces:
/// only exact re-deliveries collapse — a snapshot of the same
/// run or publication that differs in execution state, outcome,
/// reason, members or diagnostics is not a duplicate and is
/// preserved in `history` (or drives `repeat_needed`) with its
/// diagnostic intact — a late trace for
/// an older revision stays in `history` in any arrival order,
/// and repetition is expressed with run, publication and
/// member references only — never artifact bytes. Criteria
/// with no trace at all cannot appear here; that absence is
/// the dossier's gap to show, not a trace to invent.
#[must_use]
pub fn build_fabric_repeat_view(
    traces: &[FabricCriterionTrace],
    context: &FabricTraceContext,
) -> FabricRepeatView {
    // Duplicates are exact: equality over the refreshed trace
    // (execution state, outcomes, reasons, members, diagnostics
    // and evidence records included). Identity of run or
    // publication alone never collapses two different snapshots,
    // so a later failed snapshot of the same run keeps its
    // diagnostic in `history` instead of vanishing as a duplicate.
    let mut deduped: Vec<FabricCriterionTrace> = Vec::new();
    let mut duplicates_collapsed = 0usize;
    for trace in traces {
        let refreshed = refresh_trace(trace, context);
        if deduped.contains(&refreshed) {
            duplicates_collapsed += 1;
        } else {
            deduped.push(refreshed);
        }
    }
    let mut groups: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    for (index, trace) in deduped.iter().enumerate() {
        groups
            .entry((trace.task_id.clone(), trace.criterion_hash.clone()))
            .or_default()
            .push(index);
    }
    let mut current = Vec::new();
    let mut history = Vec::new();
    let mut repeat_needed = Vec::new();
    let mut selected: BTreeSet<usize> = BTreeSet::new();
    for ((task_id, criterion_hash), indices) in &groups {
        let mut ordered: Vec<usize> = indices.clone();
        ordered.sort_by(|left, right| {
            trace_sort_key(&deduped[*left]).cmp(&trace_sort_key(&deduped[*right]))
        });
        let current_index = ordered
            .iter()
            .copied()
            .find(|index| deduped[*index].speaks_for_current_revision);
        if let Some(index) = current_index {
            selected.insert(index);
            current.push(deduped[index].clone());
        } else {
            let mut reasons: BTreeSet<String> = BTreeSet::new();
            let mut references: BTreeSet<String> = BTreeSet::new();
            for index in &ordered {
                let trace = &deduped[*index];
                reasons.extend(trace.reasons.iter().cloned());
                if let Some(run_id) = &trace.fabric_run_id {
                    references.insert(format!("fabric-run:{run_id}"));
                }
                for publication in &trace.publications {
                    match &publication.publication_id {
                        Some(publication_id) => {
                            references.insert(format!("publication:{publication_id}"));
                        }
                        None => {
                            references.insert(format!("publication:{}", publication.name));
                        }
                    }
                    for member in &publication.members {
                        references.insert(format!("member:{}@{}", member.rel_path, member.sha256));
                    }
                }
            }
            repeat_needed.push(FabricRepeatEntry {
                task_id: task_id.clone(),
                criterion_hash: criterion_hash.clone(),
                criterion_text: deduped[ordered[0].clone()].criterion_text.clone(),
                reasons: reasons.into_iter().collect(),
                previous_references: references.into_iter().collect(),
            });
        }
    }
    for (index, trace) in deduped.iter().enumerate() {
        if !selected.contains(&index) {
            history.push(trace.clone());
        }
    }
    FabricRepeatView {
        current,
        history,
        repeat_needed,
        duplicates_collapsed,
    }
}

/// Opens the local-profile adapter beside the project root, over
/// the same operational-state journal the execution service uses.
pub fn open_local(project: &ProjectContext) -> Result<FabricService, FabricServiceError> {
    let store = Arc::new(hodei_boards_store::SqliteOperationStore::open_local(
        &local_store_path(project),
    )?);
    let source =
        hodei_boards_core::context_hrn(LOCAL_ACCOUNT, "BacklogSource", &default_source_id(project))
            .ok_or_else(|| FabricServiceError::Contract(FabricError::InvalidField("sourceKey")))?;
    let executions = Arc::new(ExecutionService::new(store.clone(), source)?);
    FabricService::new(executions, store)
}
