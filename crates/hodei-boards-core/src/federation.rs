//! Federated source contracts and pure rules (HST-04 / HDB-32).
//!
//! Federation is a rebuildable read projection over canonical task sources
//! registered in the HST-01 registry. It never creates a second authority:
//! global identities are qualified by the owning source HRN, revisions keep
//! Git commit SHAs and provider generations distinct, and only the planning
//! repository of a project is ever editable. Code repositories and board
//! views are navigation targets, never editable copies.
//!
//! # Layering (HDB-158)
//!
//! - [`identity`] — revision values, global identities,
//!   navigation targets and external references.
//! - [`freshness`] — observation age, the index freshness
//!   decision and the owner-revision precondition.
//! - [`coverage`] — coverage and provider statuses, the
//!   selective-clone cut and deferred-blob open checks.
//! - [`fetch`] — sync cursor keys, remote events and pages,
//!   and the apply/gap decision over one page.
//! - [`index`] — local index entries, the incremental refresh
//!   plan and ranked reads over the built map.
//!
//! This facade keeps [`FederationModelError`], re-exports every
//! public item at its original `federation::` path, and keeps
//! the sync-state coordination ([`build_status_view`]) here:
//! the freshness-versus-indexing motive is isolated in its
//! own module, and the facade only coordinates the status
//! derivation across them.

use std::fmt;

mod coverage;
mod fetch;
mod freshness;
mod identity;
mod index;

pub use coverage::{
    check_blob_on_open, plan_selective_clone, BlobOpenDecision, CoverageStatus, DeferredBlobRef,
    ObservedBlob, ProviderFailure, ProviderStatus, SelectiveClonePlan, SelectiveTaskNode,
    LARGE_BLOB_THRESHOLD_BYTES, MAX_SELECTIVE_DEPTH,
};
pub use fetch::{
    decide_fetch, FetchDecision, FetchPage, RemoteEvent, RemoteEventKind, SyncCursor,
    SyncCursorKey, MAX_FETCH_CONTENT_LEN, MAX_SYNC_REF_LEN,
};
pub use freshness::{
    check_owner_revision, index_decision, IndexDecision, RefCheck, SourceFreshness,
};
pub use identity::{
    project_navigation, ExternalReference, GlobalWorkItemId, NavigationEntry, NavigationKind,
    RevisionKind, SourceRevision, MAX_REVISION_LEN, REVISION_KIND_GIT_SHA,
    REVISION_KIND_PROVIDER_GENERATION,
};
pub use index::{
    plan_index_refresh, IndexRefreshPlan, LocalIndexEntry, LocalTaskIndex, ObservedIndexTask,
};

/// Validation errors of the pure federation model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FederationModelError {
    /// A revision does not satisfy its kind contract.
    InvalidRevision(&'static str),
    /// A global work-item identity is malformed.
    InvalidGlobalId,
    /// A navigation entry violates the single-authority rule.
    InvalidNavigation(&'static str),
    /// An external reference does not satisfy the owner-contract shape.
    InvalidExternalReference(&'static str),
    /// A source HRN is not a Boards backlog source HRN.
    InvalidSourceHrn,
    /// A sync cursor key does not satisfy its contract.
    InvalidSyncCursor(&'static str),
    /// A fetched page does not satisfy its contract.
    InvalidFetchPage(&'static str),
    /// A selective clone request does not satisfy its contract.
    InvalidSelectiveClone(&'static str),
    /// A deferred blob reference does not satisfy its contract.
    InvalidDeferredBlob(&'static str),
    /// A local index entry or observation does not satisfy its contract.
    InvalidIndex(&'static str),
}

impl fmt::Display for FederationModelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRevision(field) => write!(f, "invalid source revision: {field}"),
            Self::InvalidGlobalId => f.write_str("invalid global work-item identity"),
            Self::InvalidNavigation(reason) => write!(f, "invalid navigation entry: {reason}"),
            Self::InvalidExternalReference(field) => {
                write!(f, "invalid external reference: {field}")
            }
            Self::InvalidSourceHrn => f.write_str("invalid backlog source HRN"),
            Self::InvalidSyncCursor(field) => write!(f, "invalid sync cursor: {field}"),
            Self::InvalidFetchPage(field) => write!(f, "invalid fetch page: {field}"),
            Self::InvalidSelectiveClone(field) => {
                write!(f, "invalid selective clone request: {field}")
            }
            Self::InvalidDeferredBlob(field) => {
                write!(f, "invalid deferred blob reference: {field}")
            }
            Self::InvalidIndex(field) => write!(f, "invalid local index: {field}"),
        }
    }
}

impl std::error::Error for FederationModelError {}

/// Local sync state derived for one cursor (status view).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncState {
    /// Never fetched: no remote observation exists to report.
    Unknown,
    /// Observed, fresh, complete and nothing staged waits.
    UpToDate,
    /// Fetched events are staged but not yet integrated (SYN3).
    Behind,
    /// The remote observation is older than the allowed age.
    Stale,
    /// A sequence gap was observed; authorized rebuild is required.
    NeedsRebuild,
    /// The principal can no longer read the source; staged views were
    /// purged and nothing about the remote may be reported.
    PermissionDenied,
}

impl SyncState {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::UpToDate => "up-to-date",
            Self::Behind => "behind",
            Self::Stale => "stale",
            Self::NeedsRebuild => "needs-rebuild",
            Self::PermissionDenied => "permission-denied",
        }
    }
}

impl fmt::Display for SyncState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Offline status of one sync cursor: local base, last remote
/// observation, its age and what is still pending, with no network
/// call involved. Coverage is `Complete` only for a complete, fresh,
/// gap-free observation; a partial or stale index never certifies
/// that no blockers exist remotely.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncStatusView {
    key: SyncCursorKey,
    base_label: Option<String>,
    remote_observed: Option<SourceRevision>,
    cursor_sequence: u64,
    observed_at_unix: Option<i64>,
    age_seconds: Option<u64>,
    stale: bool,
    pending_local: usize,
    staged_upserts: usize,
    staged_tombstones: usize,
    coverage: CoverageStatus,
    state: SyncState,
}

impl SyncStatusView {
    /// Cursor key this status describes.
    #[must_use]
    pub fn key(&self) -> &SyncCursorKey {
        &self.key
    }

    /// Local integrated base label (for example a journal head),
    /// when the caller has one.
    #[must_use]
    pub fn base_label(&self) -> Option<&str> {
        self.base_label.as_deref()
    }

    /// Remote revision last observed by a fetch, when any.
    #[must_use]
    pub fn remote_observed(&self) -> Option<&SourceRevision> {
        self.remote_observed.as_ref()
    }

    /// Last persisted cursor sequence (0 when never fetched).
    #[must_use]
    pub const fn cursor_sequence(&self) -> u64 {
        self.cursor_sequence
    }

    /// Time of the last remote observation, when any.
    #[must_use]
    pub const fn observed_at_unix(&self) -> Option<i64> {
        self.observed_at_unix
    }

    /// Age of the observation at status time, when any.
    #[must_use]
    pub const fn age_seconds(&self) -> Option<u64> {
        self.age_seconds
    }

    /// Whether the observation exceeds the allowed age.
    #[must_use]
    pub const fn stale(&self) -> bool {
        self.stale
    }

    /// Local operations still unresolved (prepared/indeterminate),
    /// as reported by the caller without touching the network.
    #[must_use]
    pub const fn pending_local(&self) -> usize {
        self.pending_local
    }

    /// Staged upserts downloaded but not yet integrated.
    #[must_use]
    pub const fn staged_upserts(&self) -> usize {
        self.staged_upserts
    }

    /// Staged tombstones downloaded but not yet integrated.
    #[must_use]
    pub const fn staged_tombstones(&self) -> usize {
        self.staged_tombstones
    }

    /// Coverage of the remote observation behind this status.
    #[must_use]
    pub const fn coverage(&self) -> CoverageStatus {
        self.coverage
    }

    /// Derived local sync state.
    #[must_use]
    pub const fn state(&self) -> SyncState {
        self.state
    }
}

/// Derives the offline status view from persisted facts only.
///
/// `readable` is the caller's fresh authorization verdict: when it is
/// false the view reports `PermissionDenied` with no remote data and
/// no staged counts (the caller purges the staged replica). The base
/// label and pending-local count are caller-supplied local facts; this
/// function performs no I/O and contacts no remote.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn build_status_view(
    key: SyncCursorKey,
    cursor: Option<&SyncCursor>,
    staged_upserts: usize,
    staged_tombstones: usize,
    base_label: Option<String>,
    pending_local: usize,
    readable: bool,
    now_unix: i64,
    max_age_seconds: u64,
) -> SyncStatusView {
    if !readable {
        return SyncStatusView {
            key,
            base_label,
            remote_observed: None,
            cursor_sequence: 0,
            observed_at_unix: None,
            age_seconds: None,
            stale: false,
            pending_local,
            staged_upserts: 0,
            staged_tombstones: 0,
            coverage: CoverageStatus::Unknown,
            state: SyncState::PermissionDenied,
        };
    }
    match cursor {
        None => SyncStatusView {
            key,
            base_label,
            remote_observed: None,
            cursor_sequence: 0,
            observed_at_unix: None,
            age_seconds: None,
            stale: false,
            pending_local,
            staged_upserts: 0,
            staged_tombstones: 0,
            coverage: CoverageStatus::Unknown,
            state: SyncState::Unknown,
        },
        Some(cursor) => {
            let age_seconds = SourceFreshness::new(cursor.observed_at_unix).age_seconds(now_unix);
            let stale = cursor.is_stale(now_unix, max_age_seconds);
            let staged_total = staged_upserts.saturating_add(staged_tombstones);
            let state = if cursor.needs_rebuild {
                SyncState::NeedsRebuild
            } else if stale {
                SyncState::Stale
            } else if staged_total > 0 {
                SyncState::Behind
            } else {
                SyncState::UpToDate
            };
            let coverage = if cursor.last_page_complete && !stale && !cursor.needs_rebuild {
                CoverageStatus::Complete
            } else {
                CoverageStatus::Partial
            };
            SyncStatusView {
                key,
                base_label,
                remote_observed: cursor.revision.clone(),
                cursor_sequence: cursor.sequence,
                observed_at_unix: Some(cursor.observed_at_unix),
                age_seconds: Some(age_seconds),
                stale,
                pending_local,
                staged_upserts,
                staged_tombstones,
                coverage,
                state,
            }
        }
    }
}

#[cfg(test)]
mod tests;
