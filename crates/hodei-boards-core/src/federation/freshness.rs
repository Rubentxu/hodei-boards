//! Freshness rules (HDB-158): observation age, the index
//! freshness decision and the owner-revision precondition.
//! Pure comparisons only; adapters observe, callers persist.

use super::identity::SourceRevision;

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
