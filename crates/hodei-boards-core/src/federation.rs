//! Federated source contracts and pure rules (HST-04 / HDB-32).
//!
//! Federation is a rebuildable read projection over canonical task sources
//! registered in the HST-01 registry. It never creates a second authority:
//! global identities are qualified by the owning source HRN, revisions keep
//! Git commit SHAs and provider generations distinct, and only the planning
//! repository of a project is ever editable. Code repositories and board
//! views are navigation targets, never editable copies.

use std::collections::BTreeSet;
use std::fmt;

use hodei_hrn::Hrn;

use crate::registry::{
    AuthorityMode, BacklogSource, BoardView, CanonicalLocation, Project, SourceId,
    HRN_BACKLOG_SOURCE_TYPE,
};
use crate::work_item::HRN_SERVICE;

/// Revision kind tag for a Git commit SHA.
pub const REVISION_KIND_GIT_SHA: &str = "git-sha";
/// Revision kind tag for an external provider generation.
pub const REVISION_KIND_PROVIDER_GENERATION: &str = "provider-generation";
/// Maximum bytes accepted for a revision value.
pub const MAX_REVISION_LEN: usize = 256;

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
        }
    }
}

impl std::error::Error for FederationModelError {}

/// Whether a revision identifies a Git commit or a provider generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RevisionKind {
    /// Git commit SHA of the owning repository.
    GitSha,
    /// Opaque generation issued by an external provider.
    ProviderGeneration,
}

impl RevisionKind {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GitSha => REVISION_KIND_GIT_SHA,
            Self::ProviderGeneration => REVISION_KIND_PROVIDER_GENERATION,
        }
    }

    /// Parses the stable wire label.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            REVISION_KIND_GIT_SHA => Some(Self::GitSha),
            REVISION_KIND_PROVIDER_GENERATION => Some(Self::ProviderGeneration),
            _ => None,
        }
    }
}

impl fmt::Display for RevisionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Revision or generation observed for one source.
///
/// Git SHAs and provider generations are not interchangeable: the kind is part
/// of the value and equality, so a composed response can never present a
/// provider generation as a Git revision or vice versa.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SourceRevision {
    kind: RevisionKind,
    value: String,
    provider: Option<String>,
    git_ref: Option<String>,
}

fn is_token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.is_ascii()
        && value
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/' | '@'))
}

impl SourceRevision {
    /// Builds a Git SHA revision for a git ref (for example HEAD).
    pub fn git_sha(
        value: impl Into<String>,
        git_ref: impl Into<String>,
    ) -> Result<Self, FederationModelError> {
        let value = value.into();
        let valid_sha =
            (7..=64).contains(&value.len()) && value.chars().all(|c| c.is_ascii_hexdigit());
        if !valid_sha {
            return Err(FederationModelError::InvalidRevision("gitSha"));
        }
        let git_ref = git_ref.into();
        if !is_token(&git_ref, MAX_REVISION_LEN)
            || git_ref.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(FederationModelError::InvalidRevision("gitRef"));
        }
        Ok(Self {
            kind: RevisionKind::GitSha,
            value: value.to_ascii_lowercase(),
            provider: None,
            git_ref: Some(git_ref),
        })
    }

    /// Builds an opaque external provider generation revision.
    pub fn provider_generation(
        provider: impl Into<String>,
        generation: impl Into<String>,
    ) -> Result<Self, FederationModelError> {
        let provider = provider.into();
        if !is_token(&provider, 128)
            || provider
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(FederationModelError::InvalidRevision("provider"));
        }
        let generation = generation.into();
        if generation.is_empty()
            || generation.len() > MAX_REVISION_LEN
            || generation
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(FederationModelError::InvalidRevision("generation"));
        }
        Ok(Self {
            kind: RevisionKind::ProviderGeneration,
            value: generation,
            provider: Some(provider),
            git_ref: None,
        })
    }

    /// Parses a wire object with kind, value, provider and gitRef parts.
    pub fn from_parts(
        kind: RevisionKind,
        value: &str,
        provider: Option<&str>,
        git_ref: Option<&str>,
    ) -> Result<Self, FederationModelError> {
        match kind {
            RevisionKind::GitSha => {
                if provider.is_some() {
                    return Err(FederationModelError::InvalidRevision("provider"));
                }
                Self::git_sha(value, git_ref.unwrap_or("HEAD"))
            }
            RevisionKind::ProviderGeneration => {
                let provider = provider.ok_or(FederationModelError::InvalidRevision("provider"))?;
                if git_ref.is_some() {
                    return Err(FederationModelError::InvalidRevision("gitRef"));
                }
                Self::provider_generation(provider, value)
            }
        }
    }

    /// Revision kind.
    #[must_use]
    pub fn kind(&self) -> RevisionKind {
        self.kind
    }

    /// Revision value (Git SHA or provider generation).
    #[must_use]
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Provider that issued the generation, when applicable.
    #[must_use]
    pub fn provider(&self) -> Option<&str> {
        self.provider.as_deref()
    }

    /// Git ref the SHA was resolved from, when applicable.
    #[must_use]
    pub fn git_ref(&self) -> Option<&str> {
        self.git_ref.as_deref()
    }

    /// Whether this is a Git SHA revision.
    #[must_use]
    pub const fn is_git_sha(&self) -> bool {
        matches!(self.kind, RevisionKind::GitSha)
    }

    /// Whether this is an external provider generation.
    #[must_use]
    pub const fn is_provider_generation(&self) -> bool {
        matches!(self.kind, RevisionKind::ProviderGeneration)
    }
}

impl fmt::Display for SourceRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            RevisionKind::GitSha => write!(
                f,
                "{}@{}",
                self.value,
                self.git_ref.as_deref().unwrap_or("HEAD")
            ),
            RevisionKind::ProviderGeneration => write!(
                f,
                "{}#{}",
                self.provider.as_deref().unwrap_or("provider"),
                self.value
            ),
        }
    }
}

/// Global identity of one work item: its owning source HRN plus its visible ID.
///
/// Two sources may expose the same visible ID; the owning source HRN qualifies
/// the identity so both appear as distinct records and mutations address only
/// one owner.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GlobalWorkItemId {
    source_hrn: Hrn,
    visible_id: String,
}

impl GlobalWorkItemId {
    /// Builds the global identity for a visible id owned by a source HRN.
    pub fn new(
        source_hrn: Hrn,
        visible_id: impl Into<String>,
    ) -> Result<Self, FederationModelError> {
        if source_hrn.service() != HRN_SERVICE
            || source_hrn.resource_type() != HRN_BACKLOG_SOURCE_TYPE
        {
            return Err(FederationModelError::InvalidSourceHrn);
        }
        let visible_id = visible_id.into();
        if visible_id.is_empty()
            || visible_id.len() > 128
            || visible_id
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
            || visible_id.contains("::")
        {
            return Err(FederationModelError::InvalidGlobalId);
        }
        Ok(Self {
            source_hrn,
            visible_id,
        })
    }

    /// Parses the canonical form source-hrn::visible-id.
    pub fn parse(value: &str) -> Result<Self, FederationModelError> {
        let (source, visible) = value
            .rsplit_once("::")
            .ok_or(FederationModelError::InvalidGlobalId)?;
        let source_hrn: Hrn = source
            .parse()
            .map_err(|_| FederationModelError::InvalidSourceHrn)?;
        Self::new(source_hrn, visible)
    }

    /// Owning source HRN.
    #[must_use]
    pub fn source_hrn(&self) -> &Hrn {
        &self.source_hrn
    }

    /// Visible task identifier inside the owning source.
    #[must_use]
    pub fn visible_id(&self) -> &str {
        &self.visible_id
    }

    /// Canonical wire form source-hrn::visible-id.
    #[must_use]
    pub fn canonical(&self) -> String {
        format!("{}::{}", self.source_hrn.canonical(), self.visible_id)
    }
}

impl fmt::Display for GlobalWorkItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical())
    }
}

/// Freshness of a source observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceFreshness {
    observed_at_unix: i64,
}

impl SourceFreshness {
    /// Records an observation at a Unix timestamp.
    #[must_use]
    pub const fn new(observed_at_unix: i64) -> Self {
        Self { observed_at_unix }
    }

    /// Time the source was observed.
    #[must_use]
    pub const fn observed_at_unix(self) -> i64 {
        self.observed_at_unix
    }

    /// Age in whole seconds at now_unix (never negative).
    #[must_use]
    pub fn age_seconds(self, now_unix: i64) -> u64 {
        let delta = now_unix.saturating_sub(self.observed_at_unix);
        if delta <= 0 {
            0
        } else {
            delta as u64
        }
    }

    /// Whether the observation is older than max_age_seconds.
    #[must_use]
    pub fn is_stale(self, now_unix: i64, max_age_seconds: u64) -> bool {
        self.age_seconds(now_unix) > max_age_seconds
    }
}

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
}

impl ProviderFailure {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::PermissionDenied => "permission-denied",
            Self::LimitExhausted => "limit-exhausted",
        }
    }
}

impl fmt::Display for ProviderFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Decision of whether a derived index entry is still current.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexDecision {
    /// The indexed revision and content digest still match the source.
    Fresh,
    /// An external change moved the source; the index must be rebuilt.
    Invalidated,
}

/// Whether a cached source revision must be invalidated.
///
/// A new observation invalidates the index when the revision or the optional
/// content digest differs from what was indexed. This is pure comparison: the
/// loader/adapters observe, this rule decides.
#[must_use]
pub fn index_decision(
    indexed: Option<(&SourceRevision, Option<&str>)>,
    observed: &SourceRevision,
    observed_content_digest: Option<&str>,
) -> IndexDecision {
    match indexed {
        Some((revision, digest)) if revision == observed && digest == observed_content_digest => {
            IndexDecision::Fresh
        }
        _ => IndexDecision::Invalidated,
    }
}

/// Result of checking an owner ref precondition before a mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RefCheck {
    /// The owner ref still matches the revision the caller observed.
    Proceed,
    /// The owner ref advanced; the caller must reconcile before retrying.
    Conflict {
        /// Revision the caller expected.
        expected: SourceRevision,
        /// Revision the owner currently holds.
        actual: SourceRevision,
    },
}

/// Pure compare-and-swap precondition check for owner revisions.
#[must_use]
pub fn check_owner_revision(expected: &SourceRevision, actual: &SourceRevision) -> RefCheck {
    if expected == actual {
        RefCheck::Proceed
    } else {
        RefCheck::Conflict {
            expected: expected.clone(),
            actual: actual.clone(),
        }
    }
}

/// Maximum bytes accepted for one fetched event content payload.
pub const MAX_FETCH_CONTENT_LEN: usize = 1_048_576;
/// Maximum bytes accepted for a sync ref name.
pub const MAX_SYNC_REF_LEN: usize = 1024;

/// Key of one incremental sync cursor: verified account, owning source
/// HRN and ref. A cursor never crosses accounts, sources or refs: each
/// triple resumes independently, and a second fetch at the same cursor
/// replays nothing.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SyncCursorKey {
    account: String,
    source_hrn: Hrn,
    ref_name: String,
}

impl SyncCursorKey {
    /// Builds a cursor key. The account must be the account segment of
    /// the source HRN, so staged state can never be addressed across
    /// verified accounts.
    pub fn new(
        account: impl Into<String>,
        source_hrn: Hrn,
        ref_name: impl Into<String>,
    ) -> Result<Self, FederationModelError> {
        let account = account.into();
        if account.is_empty()
            || account.len() > 256
            || account
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(FederationModelError::InvalidSyncCursor("account"));
        }
        if source_hrn.service() != HRN_SERVICE
            || source_hrn.resource_type() != HRN_BACKLOG_SOURCE_TYPE
        {
            return Err(FederationModelError::InvalidSourceHrn);
        }
        if account != source_hrn.account() {
            return Err(FederationModelError::InvalidSyncCursor("accountMismatch"));
        }
        let ref_name = ref_name.into();
        if ref_name.is_empty()
            || ref_name.len() > MAX_SYNC_REF_LEN
            || ref_name
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(FederationModelError::InvalidSyncCursor("refName"));
        }
        Ok(Self {
            account,
            source_hrn,
            ref_name,
        })
    }

    /// Verified account the cursor belongs to.
    #[must_use]
    pub fn account(&self) -> &str {
        &self.account
    }

    /// Owning source HRN.
    #[must_use]
    pub fn source_hrn(&self) -> &Hrn {
        &self.source_hrn
    }

    /// Canonical source HRN string (storage key segment).
    #[must_use]
    pub fn source_key(&self) -> String {
        self.source_hrn.canonical()
    }

    /// Ref the cursor follows.
    #[must_use]
    pub fn ref_name(&self) -> &str {
        &self.ref_name
    }
}

/// Whether one fetched event carries content or removes the item.
///
/// Deletions travel as tombstones: a fetched page states the removal
/// explicitly instead of the absence of a row, so a partial page can
/// never be misread as a deletion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteEventKind {
    /// Item content as observed at the remote (opaque to this layer).
    Upsert {
        /// Item content payload.
        content: String,
    },
    /// The item was removed at the remote.
    Tombstone,
}

impl RemoteEventKind {
    /// Whether this event removes the item.
    #[must_use]
    pub const fn is_tombstone(&self) -> bool {
        matches!(self, Self::Tombstone)
    }

    /// Content payload of an upsert, when applicable.
    #[must_use]
    pub fn content(&self) -> Option<&str> {
        match self {
            Self::Upsert { content } => Some(content),
            Self::Tombstone => None,
        }
    }
}

fn valid_visible_item_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
        && !value.contains("::")
}

/// One sequenced remote change for one visible item id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEvent {
    sequence: u64,
    item_id: String,
    kind: RemoteEventKind,
}

impl RemoteEvent {
    fn build(
        sequence: u64,
        item_id: impl Into<String>,
        kind: RemoteEventKind,
    ) -> Result<Self, FederationModelError> {
        if sequence == 0 || sequence > i64::MAX as u64 {
            return Err(FederationModelError::InvalidFetchPage("sequence"));
        }
        let item_id = item_id.into();
        if !valid_visible_item_id(&item_id) {
            return Err(FederationModelError::InvalidFetchPage("itemId"));
        }
        if let RemoteEventKind::Upsert { content } = &kind {
            if content.is_empty() || content.len() > MAX_FETCH_CONTENT_LEN {
                return Err(FederationModelError::InvalidFetchPage("content"));
            }
        }
        Ok(Self {
            sequence,
            item_id,
            kind,
        })
    }

    /// Builds an upsert event at `sequence` for `item_id`.
    pub fn upsert(
        sequence: u64,
        item_id: impl Into<String>,
        content: impl Into<String>,
    ) -> Result<Self, FederationModelError> {
        Self::build(
            sequence,
            item_id,
            RemoteEventKind::Upsert {
                content: content.into(),
            },
        )
    }

    /// Builds a tombstone (deletion) event at `sequence` for `item_id`.
    pub fn tombstone(
        sequence: u64,
        item_id: impl Into<String>,
    ) -> Result<Self, FederationModelError> {
        Self::build(sequence, item_id, RemoteEventKind::Tombstone)
    }

    /// Remote sequence number (starts at 1).
    #[must_use]
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Visible item identifier inside the owning source.
    #[must_use]
    pub fn item_id(&self) -> &str {
        &self.item_id
    }

    /// Event kind (upsert or tombstone).
    #[must_use]
    pub fn kind(&self) -> &RemoteEventKind {
        &self.kind
    }
}

/// One page downloaded from a remote source without integrating it.
///
/// `earliest_available` is the first sequence the remote still holds;
/// together with the local cursor it exposes a history jump (the
/// cursor precedes the retained window) instead of silently resuming
/// mid-stream. `complete` states whether the remote answered the page
/// fully: an incomplete page never certifies complete coverage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchPage {
    revision: SourceRevision,
    content_digest: Option<String>,
    earliest_available: u64,
    events: Vec<RemoteEvent>,
    complete: bool,
    observed_at_unix: i64,
}

impl FetchPage {
    /// Builds and validates a fetch page: sequences strictly increase
    /// and the retained window starts at or before the first event.
    pub fn new(
        revision: SourceRevision,
        content_digest: Option<String>,
        earliest_available: u64,
        events: Vec<RemoteEvent>,
        complete: bool,
        observed_at_unix: i64,
    ) -> Result<Self, FederationModelError> {
        let page = Self {
            revision,
            content_digest,
            earliest_available,
            events,
            complete,
            observed_at_unix,
        };
        page.validate()?;
        Ok(page)
    }

    /// Validates page shape: strictly increasing sequences inside the
    /// retained window.
    pub fn validate(&self) -> Result<(), FederationModelError> {
        let mut previous: Option<u64> = None;
        for event in &self.events {
            if previous.is_some_and(|prior| event.sequence <= prior) {
                return Err(FederationModelError::InvalidFetchPage("sequences"));
            }
            previous = Some(event.sequence);
        }
        if let Some(first) = self.events.first() {
            if self.earliest_available > first.sequence {
                return Err(FederationModelError::InvalidFetchPage(
                    "earliestAvailable",
                ));
            }
        }
        Ok(())
    }

    /// Remote revision or generation observed with this page.
    #[must_use]
    pub fn revision(&self) -> &SourceRevision {
        &self.revision
    }

    /// Optional content digest of the remote at observation time.
    #[must_use]
    pub fn content_digest(&self) -> Option<&str> {
        self.content_digest.as_deref()
    }

    /// First sequence the remote still holds (0 or 1 means from start).
    #[must_use]
    pub const fn earliest_available(&self) -> u64 {
        self.earliest_available
    }

    /// Events of this page, in strictly increasing sequence order.
    #[must_use]
    pub fn events(&self) -> &[RemoteEvent] {
        &self.events
    }

    /// Whether the remote answered the page completely.
    #[must_use]
    pub const fn complete(&self) -> bool {
        self.complete
    }

    /// Time the remote was observed.
    #[must_use]
    pub const fn observed_at_unix(&self) -> i64 {
        self.observed_at_unix
    }
}

/// Persisted resume position of one sync cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncCursor {
    key: SyncCursorKey,
    sequence: u64,
    revision: Option<SourceRevision>,
    content_digest: Option<String>,
    observed_at_unix: i64,
    last_page_complete: bool,
    needs_rebuild: bool,
}

impl SyncCursor {
    /// Builds a cursor from its persisted parts.
    #[must_use]
    pub const fn new(
        key: SyncCursorKey,
        sequence: u64,
        revision: Option<SourceRevision>,
        content_digest: Option<String>,
        observed_at_unix: i64,
        last_page_complete: bool,
        needs_rebuild: bool,
    ) -> Self {
        Self {
            key,
            sequence,
            revision,
            content_digest,
            observed_at_unix,
            last_page_complete,
            needs_rebuild,
        }
    }

    /// Cursor key (account, source, ref).
    #[must_use]
    pub fn key(&self) -> &SyncCursorKey {
        &self.key
    }

    /// Last persisted sequence; 0 before the first event.
    #[must_use]
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Remote revision observed at the cursor, when known.
    #[must_use]
    pub fn revision(&self) -> Option<&SourceRevision> {
        self.revision.as_ref()
    }

    /// Content digest observed at the cursor, when known.
    #[must_use]
    pub fn content_digest(&self) -> Option<&str> {
        self.content_digest.as_deref()
    }

    /// Time the remote was last observed for this cursor.
    #[must_use]
    pub const fn observed_at_unix(&self) -> i64 {
        self.observed_at_unix
    }

    /// Whether the last fetched page answered completely.
    #[must_use]
    pub const fn last_page_complete(&self) -> bool {
        self.last_page_complete
    }

    /// Whether a sequence gap was observed; an authorized rebuild must
    /// replace the staged replica before integration may resume.
    #[must_use]
    pub const fn needs_rebuild(&self) -> bool {
        self.needs_rebuild
    }

    /// Whether the observation behind this cursor is older than allowed.
    #[must_use]
    pub fn is_stale(&self, now_unix: i64, max_age_seconds: u64) -> bool {
        SourceFreshness::new(self.observed_at_unix).is_stale(now_unix, max_age_seconds)
    }
}

/// Pure decision of applying one fetch page against a cursor.
///
/// Events at or below the cursor are duplicates and are never
/// reapplied: a second download without changes reports `UpToDate`.
/// A page whose first fresh event skips past `cursor + 1`, or with an
/// internal jump, reports `Gap` with the contiguous `prefix` that may
/// still be persisted; the caller rebuilds before resuming.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchDecision {
    /// Nothing fresh: every page event is at or below the cursor.
    UpToDate {
        /// Cursor sequence the page was compared against.
        cursor_sequence: u64,
        /// Page events skipped as already persisted.
        duplicates_skipped: usize,
    },
    /// Contiguous fresh events ready to persist, in sequence order.
    Apply {
        /// Fresh events strictly after the cursor.
        events: Vec<RemoteEvent>,
        /// Page events skipped as already persisted.
        duplicates_skipped: usize,
    },
    /// The retained remote window jumped past the cursor (or the page
    /// jumps internally). Only `prefix` is contiguous with the cursor.
    Gap {
        /// First sequence that would continue the cursor.
        expected_next: u64,
        /// First sequence the remote still holds.
        earliest_available: u64,
        /// Contiguous fresh prefix (possibly empty).
        prefix: Vec<RemoteEvent>,
        /// Page events skipped as already persisted.
        duplicates_skipped: usize,
    },
}

/// Decides how one fetch page applies against `cursor` (`None` before
/// the first fetch). Pure comparison: adapters download and stores
/// persist; this rule only decides.
pub fn decide_fetch(
    cursor: Option<&SyncCursor>,
    page: &FetchPage,
) -> Result<FetchDecision, FederationModelError> {
    page.validate()?;
    let cursor_sequence = cursor.map_or(0, |cursor| cursor.sequence);
    let mut duplicates_skipped = 0usize;
    let mut fresh: Vec<&RemoteEvent> = Vec::new();
    for event in page.events() {
        if event.sequence <= cursor_sequence {
            duplicates_skipped += 1;
        } else {
            fresh.push(event);
        }
    }
    if fresh.is_empty() {
        return Ok(FetchDecision::UpToDate {
            cursor_sequence,
            duplicates_skipped,
        });
    }
    let expected_next = cursor_sequence.saturating_add(1);
    // First sync (cursor 0) adopts the remote retained window as its
    // base; later syncs must continue exactly at the cursor.
    if cursor_sequence > 0 && fresh[0].sequence != expected_next {
        return Ok(FetchDecision::Gap {
            expected_next,
            earliest_available: page.earliest_available,
            prefix: Vec::new(),
            duplicates_skipped,
        });
    }
    let mut prefix: Vec<RemoteEvent> = Vec::new();
    let mut expected = fresh[0].sequence;
    for event in fresh {
        if event.sequence != expected {
            return Ok(FetchDecision::Gap {
                expected_next: expected,
                earliest_available: page.earliest_available,
                prefix,
                duplicates_skipped,
            });
        }
        prefix.push(event.clone());
        expected = expected.saturating_add(1);
    }
    Ok(FetchDecision::Apply {
        events: prefix,
        duplicates_skipped,
    })
}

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
            let coverage =
                if cursor.last_page_complete && !stale && !cursor.needs_rebuild {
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

/// Kind of navigation target exposed by a project selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigationKind {
    /// The project's planning repository (its single owning task source).
    PlanningRepository,
    /// A code repository binding (never owns tasks).
    CodeRepository,
    /// A read-only board view definition.
    BoardView,
}

impl NavigationKind {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PlanningRepository => "planning-repository",
            Self::CodeRepository => "code-repository",
            Self::BoardView => "board-view",
        }
    }
}

impl fmt::Display for NavigationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One navigation entry of a project selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationEntry {
    kind: NavigationKind,
    hrn: Hrn,
    name: String,
    location: Option<CanonicalLocation>,
    source_id: Option<SourceId>,
    editable: bool,
}

impl NavigationEntry {
    /// Navigation kind.
    #[must_use]
    pub fn kind(&self) -> NavigationKind {
        self.kind
    }

    /// Canonical HRN of the navigation target.
    #[must_use]
    pub fn hrn(&self) -> &Hrn {
        &self.hrn
    }

    /// Display name of the target.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Canonical location when the target has one (planning/code repositories).
    #[must_use]
    pub fn location(&self) -> Option<&CanonicalLocation> {
        self.location.as_ref()
    }

    /// Owning task source, when the target reads one.
    #[must_use]
    pub fn source_id(&self) -> Option<&SourceId> {
        self.source_id.as_ref()
    }

    /// Whether edits through Boards are allowed on this target.
    ///
    /// Only a planning repository whose source is owner-mode and read-write is
    /// editable; code repositories and board views are never editable.
    #[must_use]
    pub const fn editable(&self) -> bool {
        self.editable
    }
}

/// Builds the navigation of a project selection without creating a second
/// task authority.
///
/// The project's owning source is the single planning repository; code
/// repository bindings and board views are navigation-only targets. The
/// function fails if a code binding or view claims to be an editable task
/// authority.
pub fn project_navigation(
    project: &Project,
    source: &BacklogSource,
    views: &[BoardView],
) -> Result<Vec<NavigationEntry>, FederationModelError> {
    if source.source_id() != project.owner_source() {
        return Err(FederationModelError::InvalidNavigation(
            "planning repository must be the owning source",
        ));
    }
    let mut entries = Vec::with_capacity(1 + project.repositories().len() + views.len());
    let editable = source.is_editable() && source.authority_mode() == AuthorityMode::Owner;
    entries.push(NavigationEntry {
        kind: NavigationKind::PlanningRepository,
        hrn: source.hrn().clone(),
        name: source.source_id().to_string(),
        location: Some(source.canonical_location().clone()),
        source_id: Some(source.source_id().clone()),
        editable,
    });
    for repository in project.repositories() {
        entries.push(NavigationEntry {
            kind: NavigationKind::CodeRepository,
            hrn: repository.hrn().clone(),
            name: repository.hrn().resource_path().to_string(),
            location: Some(repository.canonical_url().clone()),
            source_id: None,
            editable: false,
        });
    }
    let mut seen_views = BTreeSet::new();
    for view in views {
        if view.project_hrn() != project.hrn() || view.account() != project.account() {
            return Err(FederationModelError::InvalidNavigation(
                "view must belong to the selected project",
            ));
        }
        if !seen_views.insert(view.hrn().canonical()) {
            return Err(FederationModelError::InvalidNavigation("duplicate view"));
        }
        entries.push(NavigationEntry {
            kind: NavigationKind::BoardView,
            hrn: view.hrn().clone(),
            name: view.name().to_string(),
            location: None,
            source_id: Some(view.source_id().clone()),
            editable: false,
        });
    }
    Ok(entries)
}

/// Opaque reference to work owned by another product.
///
/// Boards carries external references through the owning product's declared
/// contract. It never dereferences a graph service directly or copies the
/// referenced catalog/work as a second authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalReference {
    owner_product: String,
    contract: String,
    reference: String,
}

impl ExternalReference {
    /// Builds an external reference owned by a product under a contract.
    pub fn new(
        owner_product: impl Into<String>,
        contract: impl Into<String>,
        reference: impl Into<String>,
    ) -> Result<Self, FederationModelError> {
        let owner_product = owner_product.into();
        if !is_token(&owner_product, 128) {
            return Err(FederationModelError::InvalidExternalReference(
                "ownerProduct",
            ));
        }
        let contract = contract.into();
        if !is_token(&contract, 128) {
            return Err(FederationModelError::InvalidExternalReference("contract"));
        }
        let reference = reference.into();
        if reference.is_empty()
            || reference.len() > 1024
            || reference
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(FederationModelError::InvalidExternalReference("reference"));
        }
        Ok(Self {
            owner_product,
            contract,
            reference,
        })
    }

    /// Product that owns the referenced work.
    #[must_use]
    pub fn owner_product(&self) -> &str {
        &self.owner_product
    }

    /// Contract used to resolve the reference through its owner.
    #[must_use]
    pub fn contract(&self) -> &str {
        &self.contract
    }

    /// Opaque owner-owned reference value.
    #[must_use]
    pub fn reference(&self) -> &str {
        &self.reference
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(account: &str, id: &str) -> BacklogSource {
        BacklogSource::new(
            "hodei",
            "boards",
            account,
            SourceId::new(id).expect("source id"),
            CanonicalLocation::new(format!("git+file:///tmp/{id}")).expect("location"),
            AuthorityMode::Owner,
            crate::registry::SourceCapabilities::read_write(),
        )
        .expect("source")
    }

    #[test]
    fn same_visible_id_on_two_sources_has_distinct_global_identity() {
        let a = source("acme", "src-a");
        let b = source("acme", "src-b");
        let left = GlobalWorkItemId::new(a.hrn().clone(), "HDB-1").expect("left");
        let right = GlobalWorkItemId::new(b.hrn().clone(), "HDB-1").expect("right");
        assert_ne!(left, right);
        assert_ne!(left.canonical(), right.canonical());
        assert_eq!(left.visible_id(), right.visible_id());
        assert_eq!(
            GlobalWorkItemId::parse(&left.canonical()).expect("roundtrip"),
            left
        );
    }

    #[test]
    fn revision_kinds_stay_distinct() {
        let git = SourceRevision::git_sha("0123456789abcdef", "HEAD").expect("git");
        let provider = SourceRevision::provider_generation("jira", "gen-7").expect("provider");
        assert_ne!(git, provider);
        assert!(git.is_git_sha());
        assert!(provider.is_provider_generation());
        assert_eq!(git.kind().as_str(), "git-sha");
        assert_eq!(provider.kind().as_str(), "provider-generation");
        assert!(SourceRevision::git_sha("not-hex", "HEAD").is_err());
        assert!(SourceRevision::provider_generation("jira", "").is_err());
    }

    #[test]
    fn index_decision_invalidates_on_revision_or_content_change() {
        let first = SourceRevision::git_sha("0123456789abcdef", "HEAD").expect("rev");
        let second = SourceRevision::git_sha("fedcba9876543210", "HEAD").expect("rev");
        assert_eq!(
            index_decision(Some((&first, Some("digest"))), &first, Some("digest")),
            IndexDecision::Fresh
        );
        assert_eq!(
            index_decision(Some((&first, Some("digest"))), &second, Some("digest")),
            IndexDecision::Invalidated
        );
        assert_eq!(
            index_decision(Some((&first, Some("digest"))), &first, Some("other")),
            IndexDecision::Invalidated
        );
        assert_eq!(
            index_decision(None, &first, None),
            IndexDecision::Invalidated
        );
    }

    #[test]
    fn advanced_ref_is_a_recoverable_conflict_and_equal_revision_proceeds() {
        let old = SourceRevision::git_sha("0123456789abcdef", "HEAD").expect("old");
        let moved = SourceRevision::git_sha("fedcba9876543210", "HEAD").expect("moved");
        assert_eq!(check_owner_revision(&old, &old), RefCheck::Proceed);
        assert_eq!(
            check_owner_revision(&old, &moved),
            RefCheck::Conflict {
                expected: old,
                actual: moved
            }
        );
    }

    #[test]
    fn navigation_only_marks_planning_repository_editable() {
        let source = source("acme", "src-a");
        let repo = crate::registry::RepositoryBinding::new(
            "hodei",
            "boards",
            "acme",
            "code-a",
            CanonicalLocation::new("https://host/acme/code.git").expect("url"),
        )
        .expect("repo");
        let project = Project::new(
            "hodei",
            "boards",
            "acme",
            "proj",
            "Project",
            source.source_id().clone(),
            vec![repo],
        )
        .expect("project");
        let view = BoardView::new(
            "hodei",
            "boards",
            "acme",
            "main",
            "Main",
            project.hrn().clone(),
            source.source_id().clone(),
        )
        .expect("view");
        let entries = project_navigation(&project, &source, &[view]).expect("navigation");
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].kind(), NavigationKind::PlanningRepository);
        assert!(entries[0].editable());
        assert_eq!(entries[1].kind(), NavigationKind::CodeRepository);
        assert!(!entries[1].editable());
        assert_eq!(entries[2].kind(), NavigationKind::BoardView);
        assert!(!entries[2].editable());
    }

    fn sync_key(account: &str, id: &str, ref_name: &str) -> SyncCursorKey {
        let hrn: Hrn = format!("hrn:hodei:boards:global:{account}:BacklogSource/{id}")
            .parse()
            .expect("source hrn");
        SyncCursorKey::new(account, hrn, ref_name).expect("sync key")
    }

    fn git_rev(n: u64) -> SourceRevision {
        SourceRevision::git_sha(format!("{n:064x}"), "HEAD").expect("revision")
    }

    fn page(
        revision: SourceRevision,
        earliest: u64,
        events: Vec<RemoteEvent>,
    ) -> FetchPage {
        FetchPage::new(revision, None, earliest, events, true, 1_000).expect("page")
    }

    #[test]
    fn second_fetch_without_changes_reapplies_nothing() {
        let key = sync_key("acme", "src-a", "refs/heads/main");
        let events = vec![
            RemoteEvent::upsert(1, "HDB-1", "doc-v1").expect("e1"),
            RemoteEvent::tombstone(2, "HDB-2").expect("e2"),
        ];
        let first = page(git_rev(1), 1, events.clone());
        assert_eq!(
            decide_fetch(None, &first).expect("first"),
            FetchDecision::Apply {
                events: events.clone(),
                duplicates_skipped: 0,
            }
        );
        let cursor = SyncCursor::new(key, 2, Some(git_rev(1)), None, 1_000, true, false);
        assert_eq!(
            decide_fetch(Some(&cursor), &first).expect("second"),
            FetchDecision::UpToDate {
                cursor_sequence: 2,
                duplicates_skipped: 2,
            }
        );
        // A later tombstone resumes exactly after the cursor.
        let third = page(
            git_rev(2),
            1,
            vec![
                events[0].clone(),
                events[1].clone(),
                RemoteEvent::tombstone(3, "HDB-1").expect("e3"),
            ],
        );
        assert_eq!(
            decide_fetch(Some(&cursor), &third).expect("third"),
            FetchDecision::Apply {
                events: vec![RemoteEvent::tombstone(3, "HDB-1").expect("e3")],
                duplicates_skipped: 2,
            }
        );
    }

    #[test]
    fn cursor_jump_and_internal_gap_report_gap_with_contiguous_prefix() {
        let key = sync_key("acme", "src-a", "refs/heads/main");
        let cursor = SyncCursor::new(key, 2, Some(git_rev(1)), None, 1_000, true, false);
        // History jump: remote retained window starts at 10.
        let jumped = page(
            git_rev(9),
            10,
            vec![
                RemoteEvent::upsert(10, "HDB-9", "doc").expect("e10"),
                RemoteEvent::upsert(11, "HDB-10", "doc").expect("e11"),
            ],
        );
        assert_eq!(
            decide_fetch(Some(&cursor), &jumped).expect("jump"),
            FetchDecision::Gap {
                expected_next: 3,
                earliest_available: 10,
                prefix: Vec::new(),
                duplicates_skipped: 0,
            }
        );
        // Internal jump: prefix up to the gap stays applicable.
        let internal = page(
            git_rev(3),
            1,
            vec![
                RemoteEvent::upsert(3, "HDB-3", "doc").expect("e3"),
                RemoteEvent::upsert(5, "HDB-5", "doc").expect("e5"),
            ],
        );
        match decide_fetch(Some(&cursor), &internal).expect("internal") {
            FetchDecision::Gap {
                expected_next: 4,
                prefix,
                ..
            } => {
                assert_eq!(prefix.len(), 1);
                assert_eq!(prefix[0].sequence(), 3);
            }
            other => panic!("expected internal gap, got {other:?}"),
        }
    }

    #[test]
    fn sync_key_rejects_cross_account_and_bad_pages() {
        let hrn: Hrn = "hrn:hodei:boards:global:acme:BacklogSource/src-a"
            .parse()
            .expect("hrn");
        assert!(SyncCursorKey::new("other", hrn.clone(), "refs/heads/main").is_err());
        assert!(SyncCursorKey::new("acme", hrn, "bad ref").is_err());
        assert!(RemoteEvent::upsert(0, "HDB-1", "doc").is_err());
        assert!(RemoteEvent::upsert(1, "bad id", "doc").is_err());
        assert!(RemoteEvent::upsert(1, "HDB-1", "").is_err());
        // Non-increasing sequences are an invalid page.
        let bad = FetchPage::new(
            git_rev(1),
            None,
            1,
            vec![
                RemoteEvent::upsert(2, "HDB-1", "a").expect("e2"),
                RemoteEvent::upsert(2, "HDB-2", "b").expect("e2b"),
            ],
            true,
            1_000,
        );
        assert!(bad.is_err());
    }

    #[test]
    fn status_view_distinguishes_unknown_stale_behind_and_denied() {
        let key = sync_key("acme", "src-a", "refs/heads/main");
        let unknown = build_status_view(
            key.clone(),
            None,
            0,
            0,
            Some("boards:3".to_string()),
            2,
            true,
            1_000,
            3_600,
        );
        assert_eq!(unknown.state(), SyncState::Unknown);
        assert_eq!(unknown.coverage(), CoverageStatus::Unknown);
        assert_eq!(unknown.base_label(), Some("boards:3"));
        assert_eq!(unknown.pending_local(), 2);
        assert_eq!(unknown.age_seconds(), None);

        let cursor = SyncCursor::new(
            key.clone(),
            4,
            Some(git_rev(7)),
            None,
            1_000,
            true,
            false,
        );
        let behind = build_status_view(
            key.clone(),
            Some(&cursor),
            3,
            1,
            Some("boards:3".to_string()),
            0,
            true,
            1_010,
            3_600,
        );
        assert_eq!(behind.state(), SyncState::Behind);
        assert_eq!(behind.coverage(), CoverageStatus::Complete);
        assert_eq!(behind.remote_observed(), Some(&git_rev(7)));
        assert_eq!(behind.age_seconds(), Some(10));
        assert_eq!(behind.staged_tombstones(), 1);

        let stale = build_status_view(
            key.clone(),
            Some(&cursor),
            0,
            0,
            None,
            0,
            true,
            1_000 + 7_200,
            3_600,
        );
        assert_eq!(stale.state(), SyncState::Stale);
        assert_eq!(stale.coverage(), CoverageStatus::Partial);
        assert!(stale.stale());

        let denied = build_status_view(
            key,
            Some(&cursor),
            4,
            0,
            Some("boards:3".to_string()),
            1,
            false,
            1_010,
            3_600,
        );
        assert_eq!(denied.state(), SyncState::PermissionDenied);
        assert_eq!(denied.coverage(), CoverageStatus::Unknown);
        assert_eq!(denied.remote_observed(), None);
        assert_eq!(denied.staged_upserts(), 0);
        assert_eq!(denied.cursor_sequence(), 0);
    }

    #[test]
    fn external_reference_requires_owner_contract_shape() {
        let reference =
            ExternalReference::new("artifacts", "artifacts.reference@1", "artifact://abc")
                .expect("reference");
        assert_eq!(reference.owner_product(), "artifacts");
        assert!(ExternalReference::new("bad product", "contract", "ref").is_err());
        assert!(ExternalReference::new("artifacts", "contract", "with space").is_err());
    }
}
