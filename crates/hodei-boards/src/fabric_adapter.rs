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
//! [`FabricService::start_run`], which re-checks route, endpoint
//! and authorization at call time (AC6); a Factory-route request
//! is refused there even though it may be linked and observed.
//!
//! Transport is the [`FabricDriver`] seam over the pinned proto's
//! messages. The JSON fixture driver (proto-shaped
//! pages/custody/status) exercises the adapter hermetically; the
//! `fabric-wire` feature adds the real gRPC driver
//! (`WireFabricDriver` in `fabric_wire`) against a
//! configured endpoint. Without either, driver operations fail
//! honest `not-run`, never dressed as a live receipt (AC5).
//! Listing publications consults custody metadata only: no
//! method here downloads artifact bytes.

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::{
    assess_publication, build_start_run_request, sha256_hex, EvidenceRecord, FabricCommandReply,
    FabricCoverageReport, FabricCursorLedger, FabricCustodySnapshot, FabricError,
    FabricFactIdentity, FabricFactPage, FabricIdentity, FabricMapping, FabricObserveReply,
    FabricProjectionFact, FabricPublicationRef, FabricRunStatusReply, FabricRunStatusSnapshot,
    FabricStartAuthorization, FabricStartRunRequest, FabricStartSpec, FABRIC_PROTO_REVISION,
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
        if stored.kind != kind || stored.source_key != self.source_key {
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
        let link = self.run_link(request_id).await?;
        let ledger = self.latest_cursor(request_id).await?;
        let status = self.latest_status(request_id).await?;
        let custody = self.latest_custody(request_id).await?;
        let mut facts = Vec::new();
        for identity in &ledger.fact_identities {
            let fact: FabricProjectionFact = self
                .read_json(&fact_key(request_id, identity), FABRIC_FACT_KIND)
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
        let fabric_run_id = link
            .as_ref()
            .map(|link| link.fabric_run_id.clone())
            .or_else(|| ledger.fabric_run_id.clone());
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
            .count_versions(request_id, FABRIC_START_KIND, start_key)
            .await?;
        let mut start_attempts = Vec::new();
        for version in 1..=attempts_count {
            if let Some(attempt) = self
                .read_json(&start_key(request_id, version), FABRIC_START_KIND)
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
            run_link_via: link.map(|link| link.via),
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
