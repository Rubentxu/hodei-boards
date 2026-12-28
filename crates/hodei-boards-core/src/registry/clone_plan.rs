//! Clone plan (HDB-195): the pure decision over an observed
//! target state and the clone URL derived from a canonical
//! location. This module only plans; executing a clone is an
//! adapter concern outside the core.

/// Clone URL derived from a canonical location: the `git+` scheme
/// prefix and any `#fragment` are dropped, everything else is kept
/// verbatim.
#[must_use]
pub fn clone_url(canonical_location: &str) -> String {
    let without_prefix = canonical_location
        .strip_prefix("git+")
        .unwrap_or(canonical_location);
    match without_prefix.split_once('#') {
        Some((url, _fragment)) => url.to_string(),
        None => without_prefix.to_string(),
    }
}

/// State of a clone target, as reported by an adapter through Git
/// probes. The adapter classifies; the plan stays pure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetState {
    /// Nothing exists at the target.
    Absent,
    /// An empty directory exists at the target.
    EmptyDirectory,
    /// A complete Git clone of the requested repository is present.
    MatchingClone,
    /// A Git checkout of the requested repository is present but its
    /// checkout is incomplete (for example an interrupted clone).
    PartialMatchingClone,
    /// A non-empty tree that is not a clone of the requested
    /// repository occupies the target.
    ForeignNonEmpty,
}

/// Action planned for a clone target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloneAction {
    /// Clone the requested repository fresh (into a staging tree the
    /// adapter publishes only on success).
    CloneFresh,
    /// The requested repository is already cloned; download nothing.
    AlreadyPresent,
    /// Complete the partial checkout in place, preserving local work.
    ResumeInPlace,
    /// Refuse: the target holds a local tree that must not be
    /// overwritten.
    RefuseNonEmpty,
}

/// Plans a selective clone from the observed target state.
///
/// Only the requested repository is ever planned: other bindings of
/// the project play no role here, and no other structure is created.
#[must_use]
pub const fn plan_clone(state: TargetState) -> CloneAction {
    match state {
        TargetState::Absent | TargetState::EmptyDirectory => CloneAction::CloneFresh,
        TargetState::MatchingClone => CloneAction::AlreadyPresent,
        TargetState::PartialMatchingClone => CloneAction::ResumeInPlace,
        TargetState::ForeignNonEmpty => CloneAction::RefuseNonEmpty,
    }
}
