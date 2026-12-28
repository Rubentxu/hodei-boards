//! Incremental fetch (HDB-158): sync cursor keys, sequenced
//! remote events and pages, and the pure apply/gap decision.
//! Adapters download; this module only decides.

use hodei_hrn::Hrn;

use super::freshness::SourceFreshness;
use super::identity::SourceRevision;
use super::FederationModelError;
use crate::registry::HRN_BACKLOG_SOURCE_TYPE;
use crate::work_item::HRN_SERVICE;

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
            || account.chars().any(|c| c.is_control() || c.is_whitespace())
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
                return Err(FederationModelError::InvalidFetchPage("earliestAvailable"));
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
    pub(super) key: SyncCursorKey,
    pub(super) sequence: u64,
    pub(super) revision: Option<SourceRevision>,
    pub(super) content_digest: Option<String>,
    pub(super) observed_at_unix: i64,
    pub(super) last_page_complete: bool,
    pub(super) needs_rebuild: bool,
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
