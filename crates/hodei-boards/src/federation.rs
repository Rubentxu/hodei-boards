//! Federated queries over registered sources (HST-04 / HDB-32).
//!
//! The service projects work from every task source registered in the
//! verified account into one rebuildable, non-atomic view. Each item carries
//! its owning source identity and per-source revision; a failing, denied or
//! limited provider produces partial or unknown coverage instead of a false
//! absence. Mutations are routed to the single editable owner source and
//! revalidate its revision before touching any file or ref.
//!
//! The implementation is split by reason to change into private
//! submodules: `source_loader` (the local Git source adapter, its task
//! loading and the Git-backed owner write seam), `index_refresh` (the
//! derived index cache and entry rebuild), `query` (the federated
//! projection over every source), `edit` (owner edit routing),
//! `sync` (the incremental fetch service), `http_sync` (the native
//! Boards HTTP fetch/publish adapter) and `wire` (JSON shapes and
//! wire parsing). This module keeps the public facade: the shared
//! errors, port types and service structs, the index coordination
//! entry points, and it re-exports the submodule items at their
//! original paths.

mod edit;
mod http_sync;
mod index_refresh;
mod query;
mod source_loader;
mod sync;
mod wire;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_authz::VerifiedContext;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{
    BacklogSource, CoverageStatus, ExternalReference, FederationModelError, FetchPage,
    GlobalWorkItemId, NavigationEntry, ProviderFailure, ProviderStatus, RemoteEvent,
    SourceFreshness, SourceRevision, SyncMode,
};
use hodei_boards_store::SyncStore;
use hodei_hrn::Hrn;

use crate::hosted::{HostedAuthorizer, HostedError, TrustedScope};
use crate::registry::{RegistryService, ScopeError};

pub use edit::parse_edit_request;
pub use http_sync::HttpSyncAdapter;
pub use source_loader::LocalGitSourceAdapter;
pub use wire::{mutation_json, parse_revision_json, query_result_json};

/// Failure of a federation use case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FederationError {
    /// Resource absent, foreign or not visible to the principal.
    NotFound,
    /// Input does not satisfy the federation contract.
    InvalidInput(String),
    /// The owning source does not accept edits through Boards.
    NotEditable(String),
    /// The owner ref advanced past the revision the caller observed.
    RefConflict {
        /// Expected revision.
        expected: SourceRevision,
        /// Current owner revision.
        actual: SourceRevision,
        /// Conflicts are recoverable by refreshing and retrying.
        recoverable: bool,
    },
    /// The canonical file changed since the caller observed it.
    StaleFileRevision {
        /// Conflicts are recoverable by refreshing and retrying.
        recoverable: bool,
    },
    /// A source adapter reported a provider failure on a mutation path.
    Provider(ProviderFailure),
    /// The sync cursor fell out of the remote retained window. The
    /// persisted sequence did not move; the cursor is marked for a
    /// full snapshot rebuild before the download may resume.
    CursorExpired {
        /// First sequence the remote still holds.
        earliest_available: u64,
    },
    /// A paged full-snapshot download did not cover the journal
    /// from its first sequence: the retained window starts past
    /// sequence 1, or a page jumps ahead of the contiguous
    /// prefix. The previously staged replica was not replaced and
    /// the cursor is marked for rebuild.
    IncompleteSnapshot {
        /// First sequence the remote still holds.
        earliest_available: u64,
        /// First sequence the contiguous prefix needed next.
        expected_next: u64,
    },
    /// Model validation failed.
    Model(FederationModelError),
    /// Trusted authorization scope failed.
    Hosted(HostedError),
    /// Registry or storage failure.
    Storage,
}

impl fmt::Display for FederationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("resource not found"),
            Self::InvalidInput(reason) => write!(f, "invalid request: {reason}"),
            Self::NotEditable(identity) => write!(f, "source is not editable: {identity}"),
            Self::RefConflict {
                expected, actual, ..
            } => write!(
                f,
                "owner ref advanced: expected {expected}, actual {actual}"
            ),
            Self::StaleFileRevision { .. } => {
                f.write_str("task file changed since it was observed")
            }
            Self::Provider(failure) => write!(f, "provider failure: {failure}"),
            Self::CursorExpired { earliest_available } => write!(
                f,
                "journal cursor expired (earliest available {earliest_available})"
            ),
            Self::IncompleteSnapshot {
                earliest_available,
                expected_next,
            } => write!(
                f,
                "incomplete snapshot (expected next {expected_next}, earliest available {earliest_available})"
            ),
            Self::Model(error) => write!(f, "{error}"),
            Self::Hosted(error) => write!(f, "{error}"),
            Self::Storage => f.write_str("federation storage unavailable"),
        }
    }
}

impl std::error::Error for FederationError {}

impl From<ScopeError> for FederationError {
    fn from(error: ScopeError) -> Self {
        match error {
            ScopeError::NotFound => Self::NotFound,
            ScopeError::InvalidInput(reason) => Self::InvalidInput(reason),
            ScopeError::Conflict(identity) => Self::InvalidInput(format!("conflict: {identity}")),
            ScopeError::NotEditable(identity) => Self::NotEditable(identity),
            ScopeError::Storage(_) => Self::Storage,
        }
    }
}

impl From<HostedError> for FederationError {
    fn from(error: HostedError) -> Self {
        match error {
            HostedError::NotFound => Self::NotFound,
            HostedError::Storage => Self::Storage,
            other => Self::Hosted(other),
        }
    }
}

impl From<FederationModelError> for FederationError {
    fn from(error: FederationModelError) -> Self {
        Self::Model(error)
    }
}

/// Observable snapshot read from one source adapter.
#[derive(Debug, Clone)]
pub struct SourceSnapshot {
    /// Current revision or generation of the source.
    pub revision: SourceRevision,
    /// Optional content digest used to detect uncommitted external changes.
    pub content_digest: Option<String>,
    /// Tasks currently stored in the source.
    pub tasks: Vec<Task>,
    /// External references keyed by visible task id, carried through the
    /// owning product contract.
    pub external_references: BTreeMap<String, Vec<ExternalReference>>,
}

/// Conditional edit addressed to the single owning source.
#[derive(Debug, Clone)]
pub struct SourceMutationRequest {
    /// Visible task id inside the source.
    pub item_id: String,
    /// Replacement title, when requested.
    pub title: Option<String>,
    /// Replacement status, when requested.
    pub status: Option<String>,
    /// Revision the caller observed before requesting the edit.
    pub expected_revision: SourceRevision,
    /// Optional file digest the caller observed.
    pub expected_file_revision: Option<String>,
}

/// Result of applying a mutation in the owning source.
#[derive(Debug, Clone)]
pub struct SourceMutationResult {
    /// New revision of the owning source after the effect.
    pub revision: SourceRevision,
    /// New content digest of the edited task file, when available.
    pub file_revision: Option<String>,
    /// Confirmed commit or provider receipt, when available.
    pub commit: Option<String>,
}

/// Adapter port for one or more federated sources.
pub trait FederationSourceAdapter: Send + Sync {
    /// Reads one source with its current revision, or reports a typed failure.
    fn read_source(&self, source: &BacklogSource) -> Result<SourceSnapshot, ProviderFailure>;

    /// Applies a conditional edit to the owning source, revalidating the
    /// expected revision and file digest before overwriting anything.
    fn apply_edit(
        &self,
        source: &BacklogSource,
        request: &SourceMutationRequest,
    ) -> Result<SourceMutationResult, FederationError>;
}

/// Item projected from one source into a federated query.
#[derive(Debug, Clone)]
pub struct FederatedItem {
    /// Global identity qualified by the owning source HRN.
    pub global_id: GlobalWorkItemId,
    /// Owning source HRN.
    pub source_hrn: Hrn,
    /// Owning stable source id.
    pub source_id: String,
    /// Visible id inside the owning source.
    pub visible_id: String,
    /// Title as stored in the canonical source.
    pub title: String,
    /// Status as stored in the canonical source.
    pub status: String,
    /// Revision observed for the owning source when the item was indexed.
    pub revision: SourceRevision,
    /// Observation timestamp used for freshness.
    pub observed_at_unix: i64,
    /// Digest of the canonical task file observed when the item was indexed.
    /// Callers pass it back as expectedFileRevision to detect uncommitted
    /// human edits before requesting an effect.
    pub file_revision: Option<String>,
    /// External references carried through their owner contract.
    pub external_references: Vec<ExternalReference>,
}

/// Per-provider report in a federated response.
#[derive(Debug, Clone)]
pub struct FederatedProvider {
    /// Stable source id, redacted when the source itself is not readable.
    pub source_id: Option<String>,
    /// Owning source HRN, redacted together with the source id.
    pub source_hrn: Option<Hrn>,
    /// Provider read status.
    pub status: ProviderStatus,
    /// Current or last known revision, when known.
    pub revision: Option<SourceRevision>,
    /// Freshness of the observation backing this provider entry.
    pub freshness: Option<SourceFreshness>,
    /// Whether the cached index entry was reused or rebuilt.
    pub index_state: IndexState,
    /// Anonymous count of items withheld inside an otherwise readable source.
    pub withheld_items: usize,
}

/// Whether the service rebuilt or reused a cached index entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexState {
    /// Index was rebuilt from a fresh source observation.
    Rebuilt,
    /// Cached index entry matched the observed revision and digest.
    Cached,
    /// No projection was produced because the provider failed or was denied.
    Unavailable,
}

impl IndexState {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rebuilt => "rebuilt",
            Self::Cached => "cached",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Federated account projection returned by a query.
#[derive(Debug, Clone)]
pub struct FederatedQueryResult {
    /// Verified account the projection belongs to.
    pub account: String,
    /// Selection anchor project, when the query was project-scoped.
    pub project_hrn: Option<Hrn>,
    /// Always false: the projection composes per-source observations, not an
    /// atomic cross-repository snapshot.
    pub atomic_snapshot: bool,
    /// Aggregate coverage status.
    pub coverage_status: CoverageStatus,
    /// Number of authorized providers that failed.
    pub failed_sources: usize,
    /// Anonymous count of registered sources the principal cannot read.
    pub withheld_sources: usize,
    /// Per-provider reports in deterministic source order.
    pub providers: Vec<FederatedProvider>,
    /// Projected items in deterministic global-id order.
    pub items: Vec<FederatedItem>,
    /// Navigation entries when the query is project-scoped.
    pub navigation: Vec<NavigationEntry>,
}

/// Result of routing an edit to its single owner.
#[derive(Debug, Clone)]
pub struct FederatedMutation {
    /// Global identity of the edited item.
    pub global_id: GlobalWorkItemId,
    /// Owning source HRN.
    pub source_hrn: Hrn,
    /// Owning stable source id.
    pub source_id: String,
    /// New owner revision.
    pub revision: SourceRevision,
    /// New file digest, when available.
    pub file_revision: Option<String>,
    /// Confirmed commit or receipt, when available.
    pub commit: Option<String>,
}

/// Input of a federated edit request.
#[derive(Debug, Clone)]
pub struct FederatedEditRequest {
    /// Owner source HRN.
    pub source_hrn: Hrn,
    /// Visible item id inside the owner source.
    pub item_id: String,
    /// Replacement title, when requested.
    pub title: Option<String>,
    /// Replacement status, when requested.
    pub status: Option<String>,
    /// Revision observed by the caller.
    pub expected_revision: SourceRevision,
    /// Optional file digest observed by the caller.
    pub expected_file_revision: Option<String>,
}

/// Current wall-clock time in Unix seconds.
#[must_use]
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// Adapter port for incremental fetch (HDB-73 / DIST-SYN1).
///
/// Implementations download one sequenced page after
/// `after_sequence` without integrating anything: no source file, ref
/// or projection is modified by a fetch. Deterministic fakes at this
/// edge are the SYN1 test seam; production transports implement the
/// same page contract afterwards. The native Boards HTTP profile
/// is [`HttpSyncAdapter`]; it is asynchronous because the team
/// transport it reuses (the remote client) is asynchronous.
#[async_trait::async_trait]
pub trait FetchSourceAdapter: Send + Sync {
    /// Downloads the page after `after_sequence`, or reports a typed
    /// provider failure (the local cursor then stays unmoved).
    async fn fetch_events(
        &self,
        source: &BacklogSource,
        ref_name: &str,
        after_sequence: u64,
    ) -> Result<FetchPage, ProviderFailure>;
}

/// One item change offered for publication to a native remote.
///
/// Sequences are assigned by the remote, in batch order, inside
/// the confirming transaction; the publisher never invents them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishEvent {
    /// Visible item identifier inside the source.
    pub item_id: String,
    /// Replacement content, or `None` for a tombstone (removal).
    pub content: Option<String>,
}

/// One idempotent publication batch.
///
/// `idempotency_key` is the operation identity the remote confirms:
/// retrying the same key with the same writer and events after a
/// lost response returns the original receipt without publishing
/// twice; the same key with a different body is refused. The
/// confirmed commit presented with the batch is derived by the
/// adapter from the canonical batch body, so a caller retrying a
/// batch it built once always presents the same commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishBatch {
    /// Operation identity (idempotency key) of this batch.
    pub idempotency_key: String,
    /// Writer identity presented to the confirming authority.
    pub writer_id: String,
    /// Item changes in publication order.
    pub events: Vec<PublishEvent>,
}

/// Verifiable receipt returned by a native remote for one batch.
///
/// The identity fields (`idempotency_key`, `writer_id`,
/// `confirmed_commit`, `confirmed_ref_value`, `generation`) are
/// the receipt: a retry after a lost response recovers exactly
/// these fields from the stored confirmation. `sequences` carries
/// the remote-assigned sequences on the fresh confirmation; on a
/// replay the remote does not re-derive them (events are not
/// stored per operation), so the list is then empty while the
/// identity fields stay identical.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteReceipt {
    /// Operation identity this receipt confirms.
    pub idempotency_key: String,
    /// Writer whose confirmation the remote stored.
    pub writer_id: String,
    /// Fencing generation the confirmation was stored under.
    pub generation: i64,
    /// Commit digest the confirmation points at.
    pub confirmed_commit: String,
    /// Ref value after the confirmation.
    pub confirmed_ref_value: String,
    /// Remote-assigned sequences, fresh confirmations only.
    pub sequences: Vec<u64>,
}

/// Adapter port for publication to one native remote.
///
/// A publish either lands whole — confirmation, journal events
/// and receipt in the remote's single transaction — or not at
/// all; there is no partial success to reconcile. Typed provider
/// failures leave local staging, cursor and work untouched, so
/// the same batch can be retried as-is.
#[async_trait::async_trait]
pub trait PublishSourceAdapter: Send + Sync {
    /// Publishes `batch` and returns the remote receipt, or
    /// reports a typed provider failure.
    async fn publish_events(
        &self,
        source: &BacklogSource,
        ref_name: &str,
        batch: &PublishBatch,
    ) -> Result<RemoteReceipt, ProviderFailure>;
}

/// Outcome of one fetch or authorized rebuild.
#[derive(Debug, Clone)]
pub struct FetchReport {
    /// Owning source HRN.
    pub source_hrn: Hrn,
    /// Ref that was fetched.
    pub ref_name: String,
    /// Whether the remote had nothing fresh at the cursor.
    pub already_up_to_date: bool,
    /// Events newly persisted into the staged replica.
    pub applied: usize,
    /// Persisted events that remove their item (tombstones).
    pub tombstones_applied: usize,
    /// Page events skipped because the cursor already covered them.
    pub duplicates_skipped: usize,
    /// Cursor sequence before the call.
    pub cursor_before: u64,
    /// Cursor sequence after persisting (unchanged on failure/gap).
    pub cursor_after: u64,
    /// Remote revision observed with the page, when known.
    pub revision: Option<SourceRevision>,
    /// Coverage of the observation behind this report.
    pub coverage: CoverageStatus,
    /// Whether an authorized rebuild is required before resuming.
    pub needs_rebuild: bool,
}

/// Per-stream outcome of a paged initial-copy batch (HDB-389).
///
/// Streams are addressed by identity (source HRN plus ref), never by
/// display name, so homonymous clones stay distinct selections. A
/// failed stream never rolls back streams that already completed:
/// their staged rows and cursors stay exactly as persisted, and the
/// failed stream reports its typed reason as pending.
#[derive(Debug)]
pub struct InitialCopyOutcome {
    /// Owning source HRN of the stream.
    pub source_hrn: Hrn,
    /// Ref of the stream.
    pub ref_name: String,
    /// Paged download result for this stream.
    pub result: Result<FetchReport, FederationError>,
}

/// Outcome of a mode-gated sync advance (HDB-77 / DIST-SYN5).
///
/// `network_opened` is the evidence that offline and unordered
/// manual runs never touched the adapter; `dry_run` previews call
/// the adapter but persist nothing (no staged rows, no cursor).
/// `staged` is the already-persisted replica the caller feeds to
/// the SYN3 merge orchestration, loaded without integrating it.
#[derive(Debug, Clone)]
pub struct SyncFetchAdvance {
    /// Mode of the run that produced this advance.
    pub mode: SyncMode,
    /// Whether the fetch adapter was called at all.
    pub network_opened: bool,
    /// Whether this advance only previewed a download.
    pub dry_run: bool,
    /// Whether the outcome is provisional (offline or unordered).
    pub provisional: bool,
    /// Why no download happened, when applicable.
    pub skipped_reason: Option<&'static str>,
    /// Fetch report, when a download was attempted. In a dry run
    /// its counts describe what would be persisted and its cursor
    /// never moved.
    pub report: Option<FetchReport>,
    /// Staged events persisted before this call (the replica the
    /// merge orchestration consumes).
    pub staged: Vec<RemoteEvent>,
}

/// Federated query and mutation service over the registry and adapters.
pub struct FederationService {
    authorizer: Arc<HostedAuthorizer>,
    registry: Arc<RegistryService>,
    adapter: Arc<dyn FederationSourceAdapter>,
    index: RwLock<index_refresh::SourceIndex>,
}

impl FederationService {
    /// Builds the service over the shared evaluator, registry and adapter.
    #[must_use]
    pub fn new(
        authorizer: Arc<HostedAuthorizer>,
        registry: Arc<RegistryService>,
        adapter: Arc<dyn FederationSourceAdapter>,
    ) -> Self {
        Self {
            authorizer,
            registry,
            adapter,
            index: RwLock::new(BTreeMap::new()),
        }
    }

    /// Shared evaluator handle.
    #[must_use]
    pub fn authorizer(&self) -> Arc<HostedAuthorizer> {
        Arc::clone(&self.authorizer)
    }

    /// Clears the derived index of the verified account.
    ///
    /// This only drops derived state; canonical sources, registry records and
    /// durable records are never touched.
    pub fn clear_index(&self, context: &VerifiedContext) {
        index_refresh::clear_account(&self.index, context.account().as_str());
    }

    /// Removes one source entry from the derived index.
    fn invalidate_source(&self, account: &str, source_key: &str) {
        index_refresh::invalidate_source(&self.index, account, source_key);
    }

    fn scope_for_source(
        &self,
        context: &VerifiedContext,
        source: &BacklogSource,
    ) -> Result<TrustedScope, FederationError> {
        let project_hrn = self
            .registry
            .find_project_hrn_for_source(context, source.source_id())
            .map_err(FederationError::from)?;
        TrustedScope::new(
            context.account().as_str(),
            project_hrn,
            source.hrn().clone(),
        )
        .map_err(FederationError::from)
    }
}

/// Fetch/status service over the registry, authorizer and sync store.
///
/// Fetch only stages downloaded events and advances the cursor after
/// persisting them; it never integrates, never touches the federated
/// query index and never moves any source HEAD, so a background fetch
/// cannot invalidate the revision an earlier edit observed. Status is
/// computed from persisted facts only and works with no network.
pub struct SyncService {
    authorizer: Arc<HostedAuthorizer>,
    registry: Arc<RegistryService>,
    adapter: Arc<dyn FetchSourceAdapter>,
    store: Arc<dyn SyncStore>,
}
