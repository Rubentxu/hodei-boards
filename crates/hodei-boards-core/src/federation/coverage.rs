//! Coverage (HDB-158): response coverage statuses, the
//! selective-clone cut and deferred-blob open checks. A partial
//! or unknown coverage never certifies resolved absence.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::identity::{is_token, GlobalWorkItemId};
use super::FederationModelError;

/// Coverage state of a federated response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverageStatus {
    /// Every registered source answered completely within the authorized scope.
    Complete,
    /// Some sources or records were withheld, failed or limited.
    Partial,
    /// No source could be observed, so absence cannot be asserted.
    Unknown,
}

impl CoverageStatus {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for CoverageStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Outcome of reading one federated provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderStatus {
    /// Provider read succeeded.
    Ok,
    /// Provider could not be reached or failed.
    Unavailable,
    /// Credentials or authorization denied the provider read.
    PermissionDenied,
    /// A provider or tenant limit was exhausted.
    LimitExhausted,
}

impl ProviderStatus {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Unavailable => "unavailable",
            Self::PermissionDenied => "permission-denied",
            Self::LimitExhausted => "limit-exhausted",
        }
    }

    /// Maps a read failure to its provider status.
    #[must_use]
    pub const fn from_failure(failure: ProviderFailure) -> Self {
        match failure {
            ProviderFailure::Unavailable => Self::Unavailable,
            ProviderFailure::PermissionDenied => Self::PermissionDenied,
            ProviderFailure::LimitExhausted => Self::LimitExhausted,
            // The coarse query status has no expired variant; the
            // read did not succeed. Sync paths keep the typed
            // `CursorExpired` failure instead of this mapping.
            ProviderFailure::CursorExpired { .. } => Self::Unavailable,
        }
    }

    /// Whether the provider answered within scope.
    #[must_use]
    pub const fn is_ok(self) -> bool {
        matches!(self, Self::Ok)
    }
}

impl fmt::Display for ProviderStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Failure reason of a source/provider read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderFailure {
    /// Provider unreachable or failed.
    Unavailable,
    /// Permission denied for the provider or source.
    PermissionDenied,
    /// Provider or tenant limit exhausted.
    LimitExhausted,
    /// The caller's sequence cursor fell out of the retained window
    /// the remote still holds. Distinct from `Unavailable`: the
    /// remote answered, and the only honest continuation is a full
    /// snapshot rebuild, never a blind retry from the stale cursor.
    CursorExpired {
        /// First sequence the remote still holds.
        earliest_available: u64,
    },
}

impl ProviderFailure {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::PermissionDenied => "permission-denied",
            Self::LimitExhausted => "limit-exhausted",
            Self::CursorExpired { .. } => "cursor-expired",
        }
    }
}

impl fmt::Display for ProviderFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CursorExpired { earliest_available } => {
                write!(
                    f,
                    "cursor-expired (earliest available {earliest_available})"
                )
            }
            other => f.write_str(other.as_str()),
        }
    }
}

/// Maximum dependency depth accepted by a selective clone request.
/// The root task sits at depth 0, so depth 2 reaches the dependencies
/// of the root dependencies.
pub const MAX_SELECTIVE_DEPTH: u32 = 16;

/// Blobs at or above this size are deferred by a selective clone
/// instead of being downloaded with the cut.
pub const LARGE_BLOB_THRESHOLD_BYTES: u64 = 1_048_576;

/// One task of the catalog a selective clone cut is planned against:
/// its global identity plus the direct dependencies it points at.
/// The identity already carries the owning source, so a dependency
/// edge can cross sources without ambiguity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectiveTaskNode {
    pub(super) id: GlobalWorkItemId,
    pub(super) dependencies: Vec<GlobalWorkItemId>,
}

impl SelectiveTaskNode {
    /// Builds one catalog node from its identity and direct
    /// dependency identities.
    #[must_use]
    pub fn new(id: GlobalWorkItemId, dependencies: Vec<GlobalWorkItemId>) -> Self {
        Self { id, dependencies }
    }

    /// Global identity of this task.
    #[must_use]
    pub fn id(&self) -> &GlobalWorkItemId {
        &self.id
    }

    /// Direct dependency identities, as declared.
    #[must_use]
    pub fn dependencies(&self) -> &[GlobalWorkItemId] {
        &self.dependencies
    }
}

/// Reference to one evidence blob owned by a task of the cut.
///
/// Large blobs are only referenced, never downloaded with the cut:
/// the reference pins the expected size and, when known, the SHA-256
/// digest the open-time check verifies against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeferredBlobRef {
    task: GlobalWorkItemId,
    locator: String,
    size_bytes: u64,
    sha256: Option<String>,
}

impl DeferredBlobRef {
    /// Builds and validates a blob reference. A declared digest must
    /// be a 64-digit hex SHA-256; it is stored lowercased.
    pub fn new(
        task: GlobalWorkItemId,
        locator: impl Into<String>,
        size_bytes: u64,
        sha256: Option<String>,
    ) -> Result<Self, FederationModelError> {
        let locator = locator.into();
        if !is_token(&locator, 1024) {
            return Err(FederationModelError::InvalidDeferredBlob("locator"));
        }
        let sha256 = match sha256 {
            Some(digest) => {
                let valid = digest.len() == 64 && digest.chars().all(|c| c.is_ascii_hexdigit());
                if !valid {
                    return Err(FederationModelError::InvalidDeferredBlob("sha256"));
                }
                Some(digest.to_ascii_lowercase())
            }
            None => None,
        };
        Ok(Self {
            task,
            locator,
            size_bytes,
            sha256,
        })
    }

    /// Task that owns this blob.
    #[must_use]
    pub fn task(&self) -> &GlobalWorkItemId {
        &self.task
    }

    /// Locator (path or URL) of the blob at its origin.
    #[must_use]
    pub fn locator(&self) -> &str {
        &self.locator
    }

    /// Expected blob size in bytes.
    #[must_use]
    pub const fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    /// Pinned SHA-256 digest, when the reference declares one.
    #[must_use]
    pub fn sha256(&self) -> Option<&str> {
        self.sha256.as_deref()
    }

    /// Whether this blob is large and therefore deferred.
    #[must_use]
    pub const fn is_large(&self) -> bool {
        self.size_bytes >= LARGE_BLOB_THRESHOLD_BYTES
    }
}

/// Size and digest observed when a deferred blob is opened. The
/// adapter observes; [`check_blob_on_open`] only decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedBlob {
    size_bytes: u64,
    sha256: Option<String>,
}

impl ObservedBlob {
    /// Records one observation of an opened blob.
    #[must_use]
    pub fn new(size_bytes: u64, sha256: Option<String>) -> Self {
        Self {
            size_bytes,
            sha256: sha256.map(|digest| digest.to_ascii_lowercase()),
        }
    }

    /// Observed size in bytes.
    #[must_use]
    pub const fn size_bytes(&self) -> u64 {
        self.size_bytes
    }

    /// Observed SHA-256 digest, when computed on open.
    #[must_use]
    pub fn sha256(&self) -> Option<&str> {
        self.sha256.as_deref()
    }
}

/// Decision of opening one deferred blob against its reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlobOpenDecision {
    /// Size matches and the digest matches where both are pinned.
    Proceed,
    /// Nothing was observed: the blob still has to be fetched.
    NeedsFetch,
    /// The observed size differs from the pinned size: an external
    /// edit moved the origin; only this blob is affected.
    SizeMismatch {
        /// Pinned size in bytes.
        expected: u64,
        /// Observed size in bytes.
        observed: u64,
    },
    /// The reference pins a digest but the opened blob reports none.
    DigestMissing,
    /// The observed digest differs from the pinned digest.
    DigestMismatch {
        /// Pinned digest.
        expected: String,
        /// Observed digest.
        observed: String,
    },
}

/// Checks a deferred blob at open time. A reference without a pinned
/// digest can only be size-checked; presence alone never proceeds.
#[must_use]
pub fn check_blob_on_open(
    reference: &DeferredBlobRef,
    observed: Option<&ObservedBlob>,
) -> BlobOpenDecision {
    let Some(observed) = observed else {
        return BlobOpenDecision::NeedsFetch;
    };
    if observed.size_bytes != reference.size_bytes {
        return BlobOpenDecision::SizeMismatch {
            expected: reference.size_bytes,
            observed: observed.size_bytes,
        };
    }
    match (&reference.sha256, &observed.sha256) {
        (Some(expected), Some(actual)) if expected != actual => BlobOpenDecision::DigestMismatch {
            expected: expected.clone(),
            observed: actual.clone(),
        },
        (Some(_), None) => BlobOpenDecision::DigestMissing,
        _ => BlobOpenDecision::Proceed,
    }
}

/// Result of planning one selective clone cut for an ephemeral
/// sandbox: the task plus its dependencies up to the requested
/// depth. Coverage is `Complete` only when the whole dependency
/// closure fits inside the depth and every referenced task exists;
/// otherwise it is `Partial` and the tasks left outside are named,
/// never presented as resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectiveClonePlan {
    root: GlobalWorkItemId,
    depth: u32,
    coverage: CoverageStatus,
    included: Vec<GlobalWorkItemId>,
    outside_depth: Vec<GlobalWorkItemId>,
    missing: Vec<GlobalWorkItemId>,
    download_blobs: Vec<DeferredBlobRef>,
    deferred_blobs: Vec<DeferredBlobRef>,
}

impl SelectiveClonePlan {
    /// Root task of the cut.
    #[must_use]
    pub fn root(&self) -> &GlobalWorkItemId {
        &self.root
    }

    /// Requested dependency depth (root at depth 0).
    #[must_use]
    pub const fn depth(&self) -> u32 {
        self.depth
    }

    /// Coverage of the cut: `Complete` only for a full closure.
    #[must_use]
    pub const fn coverage(&self) -> CoverageStatus {
        self.coverage
    }

    /// Tasks downloaded with the cut, sorted by canonical identity.
    #[must_use]
    pub fn included(&self) -> &[GlobalWorkItemId] {
        &self.included
    }

    /// Dependencies referenced from the cut boundary that sit beyond
    /// the requested depth. They are pending, never resolved.
    #[must_use]
    pub fn outside_depth(&self) -> &[GlobalWorkItemId] {
        &self.outside_depth
    }

    /// Dependencies inside the requested depth that the catalog
    /// does not hold. They are pending, never resolved.
    #[must_use]
    pub fn missing(&self) -> &[GlobalWorkItemId] {
        &self.missing
    }

    /// Small blobs of included tasks, downloaded with the cut.
    #[must_use]
    pub fn download_blobs(&self) -> &[DeferredBlobRef] {
        &self.download_blobs
    }

    /// Large blobs of included tasks, deferred until opened.
    #[must_use]
    pub fn deferred_blobs(&self) -> &[DeferredBlobRef] {
        &self.deferred_blobs
    }

    /// Whether `id` was downloaded with this cut. A task outside the
    /// depth or missing from the catalog is never resolved.
    #[must_use]
    pub fn is_resolved(&self, id: &GlobalWorkItemId) -> bool {
        self.included.contains(id)
    }
}

/// Plans a selective clone cut by dependency depth over `catalog`.
///
/// Breadth-first from `root`: tasks at distance at most `depth` are
/// included; their dependencies beyond the depth are reported in
/// `outside_depth`, and references the catalog cannot answer inside
/// the depth in `missing`. Cycles terminate on the visited set.
/// Blobs of included tasks split by [`DeferredBlobRef::is_large`];
/// blobs of tasks outside the cut are ignored. All output lists are
/// deterministically sorted.
pub fn plan_selective_clone(
    root: &GlobalWorkItemId,
    depth: u32,
    catalog: &[SelectiveTaskNode],
    blobs: &[DeferredBlobRef],
) -> Result<SelectiveClonePlan, FederationModelError> {
    if depth > MAX_SELECTIVE_DEPTH {
        return Err(FederationModelError::InvalidSelectiveClone("depth"));
    }
    let mut by_id: BTreeMap<String, &SelectiveTaskNode> = BTreeMap::new();
    for node in catalog {
        if by_id.insert(node.id.canonical(), node).is_some() {
            return Err(FederationModelError::InvalidSelectiveClone("duplicateTask"));
        }
    }
    if !by_id.contains_key(&root.canonical()) {
        return Err(FederationModelError::InvalidSelectiveClone("rootNotFound"));
    }
    let mut included_set: BTreeSet<String> = BTreeSet::new();
    let mut included: Vec<GlobalWorkItemId> = Vec::new();
    let mut outside: BTreeMap<String, GlobalWorkItemId> = BTreeMap::new();
    let mut missing: BTreeMap<String, GlobalWorkItemId> = BTreeMap::new();
    included_set.insert(root.canonical());
    included.push(root.clone());
    let mut frontier: Vec<&SelectiveTaskNode> = vec![by_id[root.canonical().as_str()]];
    for _level in 0..depth {
        let mut next: Vec<&SelectiveTaskNode> = Vec::new();
        for node in &frontier {
            for dependency in &node.dependencies {
                let key = dependency.canonical();
                if included_set.contains(&key) {
                    continue;
                }
                match by_id.get(&key) {
                    Some(child) => {
                        included_set.insert(key);
                        included.push(dependency.clone());
                        next.push(child);
                    }
                    None => {
                        missing.entry(key).or_insert_with(|| dependency.clone());
                    }
                }
            }
        }
        if next.is_empty() {
            break;
        }
        next.sort_by_key(|node| node.id.canonical());
        next.dedup_by(|a, b| a.id == b.id);
        frontier = next;
    }
    // Boundary: dependencies of the deepest included level sit
    // outside the cut and stay unresolved, whether or not the
    // catalog could answer them at a greater depth. A dependency
    // already classified as missing inside the depth is never
    // reclassified as outside the cut.
    for node in &frontier {
        for dependency in &node.dependencies {
            let key = dependency.canonical();
            if !included_set.contains(&key) && !missing.contains_key(&key) {
                outside.entry(key).or_insert_with(|| dependency.clone());
            }
        }
    }
    included.sort_by_key(|id| id.canonical());
    let outside_depth: Vec<GlobalWorkItemId> = outside.into_values().collect();
    let missing: Vec<GlobalWorkItemId> = missing.into_values().collect();
    let coverage = if outside_depth.is_empty() && missing.is_empty() {
        CoverageStatus::Complete
    } else {
        CoverageStatus::Partial
    };
    let mut download_blobs: Vec<DeferredBlobRef> = Vec::new();
    let mut deferred_blobs: Vec<DeferredBlobRef> = Vec::new();
    for blob in blobs {
        if !included_set.contains(&blob.task.canonical()) {
            continue;
        }
        if blob.is_large() {
            deferred_blobs.push(blob.clone());
        } else {
            download_blobs.push(blob.clone());
        }
    }
    let blob_key = |blob: &DeferredBlobRef| (blob.task.canonical(), blob.locator.clone());
    download_blobs.sort_by_key(blob_key);
    download_blobs.dedup_by(|a, b| a.task == b.task && a.locator == b.locator);
    deferred_blobs.sort_by_key(blob_key);
    deferred_blobs.dedup_by(|a, b| a.task == b.task && a.locator == b.locator);
    Ok(SelectiveClonePlan {
        root: root.clone(),
        depth,
        coverage,
        included,
        outside_depth,
        missing,
        download_blobs,
        deferred_blobs,
    })
}
