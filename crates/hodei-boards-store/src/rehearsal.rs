//! Reversible rehearsal of an import plan over a trial destination
//! (HDB-97 / DIST-MIG2).
//!
//! The import preview (HDB-96, in `hodei-boards-backlog`) pins a plan:
//! every element carries its relative path and SHA-256 fingerprint.
//! This module is the parcours that *applies* such a plan to a
//! rehearsal destination — never the real Home, never production —
//! and later reverses it. Each element moves through the operation
//! journal ([`crate::journal`]) under one deterministic idempotency
//! key, so the run is interruptible and resumable: an element already
//! confirmed replays as already-applied, an element left prepared by
//! a crash is reconciled against the bytes actually present in the
//! destination, and no element is ever applied twice. The source
//! tree is only read; it stays operative (and byte-identical) for the
//! whole rehearsal.
//!
//! Authority stays single and explicit. Applying writes a marker
//! file ([`REHEARSAL_MARKER_FILE`]) into the destination claiming
//! the rehearsal identity; reverting requires that exact marker,
//! removes only the files the rehearsal placed (and only when their
//! bytes still match the plan), preserves every later test write,
//! and finally removes the marker, leaving the source as the one
//! active authority. Nothing here archives, deletes or cuts over a
//! production authority: the real authority change is out of scope
//! for DIST-MIG2 and no function in this module performs it. Applying
//! to the source itself, or to a destination nested inside the
//! source (or the reverse), is refused.
//!
//! Only plan elements are copied: private references and excluded
//! entries of a preview never enter a [`RehearsalPlan`], scripts are
//! copied as inert files and never executed, and the journal
//! database must live outside the destination tree (the caller's
//! [`OperationStore`](crate::journal::OperationStore) owns that
//! path), so reconciliation never mistakes operational state for
//! imported content.
//!
//! Split in HDB-191 by reason to change into private
//! submodules: `inventory` (filesystem observation: tree
//! disjointness, relative joining and rendering, and file
//! fingerprints), `apply` (claiming the destination and
//! journaled copying), `compare` (plan against destination
//! bytes) and `revert` (settling placed files back out).
//! This facade keeps the coordination: the plan and marker
//! contract, marker reading and the writer lease, so
//! surface, order, errors and effects are
//! unchanged, and no submodule depends on a sibling that
//! depends back on it.

mod apply;
mod compare;
mod inventory;
mod revert;

use std::fmt;
use std::path::Path;

use crate::journal::{
    canonical_source_key, check_actor, OpStoreError, OperationStore, WriterLease,
};

pub use apply::{
    apply_rehearsal, rehearsal_apply_key, rehearsal_apply_ref, ApplyEntry, ApplyEntryStatus,
    ApplyOptions, ApplyReport,
};
pub use compare::{compare_rehearsal, ComparisonEntry, ComparisonStatus, RehearsalComparison};
pub use revert::{
    rehearsal_revert_key, rehearsal_revert_ref, revert_rehearsal, RevertEntry, RevertOutcome,
    RevertReport,
};

/// Schema version of the rehearsal marker written into a destination.
pub const REHEARSAL_SCHEMA_VERSION: u32 = 1;

/// Marker file claiming rehearsal authority inside a destination.
pub const REHEARSAL_MARKER_FILE: &str = ".hodei-rehearsal.json";

/// Failure of a rehearsal apply, compare or revert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RehearsalError {
    /// Caller input does not satisfy the rehearsal contract.
    InvalidInput(String),
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system (or storage) message.
        message: String,
    },
    /// The operation journal refused a transition.
    Journal(OpStoreError),
    /// Source and destination are the same tree.
    SourceEqualsDestination,
    /// The destination lies inside the source tree.
    DestinationInsideSource,
    /// The source lies inside the destination tree.
    SourceInsideDestination,
    /// The destination carries no rehearsal marker (or is absent):
    /// there is no rehearsal authority to revert or compare against
    /// as an active trial.
    DestinationNotRehearsal,
    /// The destination marker names a different rehearsal.
    MarkerMismatch {
        /// Rehearsal identity presented by the caller.
        expected: String,
        /// Rehearsal identity recorded in the destination marker.
        actual: String,
    },
    /// A source file no longer matches the fingerprint pinned by
    /// the plan, so copying it would import different bytes than
    /// the previewed ones.
    SourceDrift {
        /// Plan-relative path whose source bytes drifted.
        path: String,
    },
    /// The destination bytes for an element conflict with the
    /// journal record (a confirmed element was altered, or a
    /// terminally failed element was presented again).
    ElementConflict {
        /// Plan-relative path in conflict.
        path: String,
    },
}

impl fmt::Display for RehearsalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => write!(f, "invalid rehearsal input: {message}"),
            Self::Io { path, message } => write!(f, "cannot access {path}: {message}"),
            Self::Journal(error) => write!(f, "{error}"),
            Self::SourceEqualsDestination => {
                write!(f, "rehearsal source and destination are the same tree")
            }
            Self::DestinationInsideSource => {
                write!(f, "rehearsal destination lies inside the source tree")
            }
            Self::SourceInsideDestination => {
                write!(f, "rehearsal source lies inside the destination tree")
            }
            Self::DestinationNotRehearsal => {
                write!(f, "destination holds no active rehearsal marker")
            }
            Self::MarkerMismatch { expected, actual } => write!(
                f,
                "rehearsal marker {actual} does not match presented {expected}"
            ),
            Self::SourceDrift { path } => {
                write!(
                    f,
                    "source element {path} drifted from the pinned fingerprint"
                )
            }
            Self::ElementConflict { path } => {
                write!(
                    f,
                    "destination element {path} conflicts with the rehearsal journal"
                )
            }
        }
    }
}

impl std::error::Error for RehearsalError {}

impl From<OpStoreError> for RehearsalError {
    fn from(error: OpStoreError) -> Self {
        Self::Journal(error)
    }
}

fn io_at(path: &Path, error: &std::io::Error) -> RehearsalError {
    RehearsalError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

fn invalid(message: impl Into<String>) -> RehearsalError {
    RehearsalError::InvalidInput(message.into())
}

/// One planned element: a forward-slash path relative to the
/// source (and, after applying, destination) root plus the SHA-256
/// fingerprint of its exact bytes, as pinned by the import preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RehearsalElement {
    /// Path relative to the tree root, forward slashes, never
    /// absolute and never escaping the root.
    pub path: String,
    /// Lowercase hex SHA-256 of the element bytes (64 characters).
    pub fingerprint: String,
}

fn check_fingerprint(value: &str, field: &'static str) -> Result<(), RehearsalError> {
    let valid = value.len() == 64
        && value
            .chars()
            .all(|ch| ch.is_ascii_digit() || ('a'..='f').contains(&ch));
    if valid {
        Ok(())
    } else {
        Err(invalid(format!(
            "{field} must be a lowercase SHA-256 hex fingerprint"
        )))
    }
}

fn check_element_path(path: &str) -> Result<(), RehearsalError> {
    if path.is_empty() || path.len() > 1024 {
        return Err(invalid(
            "element path must be non-empty and at most 1024 bytes",
        ));
    }
    if path.starts_with('/') || path.contains('\\') || path.chars().any(char::is_control) {
        return Err(invalid(
            "element path must be a relative forward-slash path",
        ));
    }
    if path == REHEARSAL_MARKER_FILE {
        return Err(invalid("element path collides with the rehearsal marker"));
    }
    for segment in path.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(invalid(
                "element path must not contain empty, dot or dot-dot segments",
            ));
        }
    }
    Ok(())
}

fn check_rehearsal_id(value: &str) -> Result<(), RehearsalError> {
    let valid = !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'));
    if valid {
        Ok(())
    } else {
        Err(invalid(
            "rehearsalId must be 1-64 letters, digits, '-', '_' or '.'",
        ))
    }
}

/// A pinned import plan reduced to what a rehearsal applies: the
/// rehearsal identity, the preview fingerprint the plan was taken
/// from, the journal authority (canonical source HRN and writer),
/// and the elements to copy, sorted by path. Callers build it from
/// the `Source` elements of an import preview; private references
/// and excluded entries never belong in a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RehearsalPlan {
    /// Rehearsal identity: names the marker, the journal keys and
    /// the refs, so one destination cannot silently host two trials.
    pub rehearsal_id: String,
    /// Fingerprint of the import preview this plan was taken from.
    pub preview_fingerprint: String,
    /// Canonical source HRN the journal operations belong to.
    pub source_key: String,
    /// Writer identity holding the rehearsal lease.
    pub writer_id: String,
    /// Elements to apply, sorted strictly by path.
    pub elements: Vec<RehearsalElement>,
}

impl RehearsalPlan {
    fn validate(&self) -> Result<(), RehearsalError> {
        check_rehearsal_id(&self.rehearsal_id)?;
        check_fingerprint(&self.preview_fingerprint, "previewFingerprint")?;
        canonical_source_key(&self.source_key)
            .map_err(|_| invalid("sourceKey must be a canonical HRN"))?;
        check_actor(&self.writer_id, "writerId").map_err(RehearsalError::from)?;
        if self.elements.is_empty() {
            return Err(invalid("rehearsal plan must carry at least one element"));
        }
        let mut previous: Option<&str> = None;
        for element in &self.elements {
            check_element_path(&element.path)?;
            check_fingerprint(&element.fingerprint, "element fingerprint")?;
            if let Some(previous) = previous {
                if previous >= element.path.as_str() {
                    return Err(invalid(
                        "rehearsal elements must be sorted strictly by path",
                    ));
                }
            }
            previous = Some(element.path.as_str());
        }
        Ok(())
    }
}

/// Marker recorded inside an active rehearsal destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RehearsalMarker {
    /// Marker schema version.
    pub schema_version: u32,
    /// Rehearsal identity claiming the destination.
    pub rehearsal_id: String,
    /// Preview fingerprint the rehearsal applies.
    pub preview_fingerprint: String,
}

impl RehearsalMarker {
    fn render_json(&self) -> String {
        format!(
            "{{\"schemaVersion\":{},\"rehearsalId\":\"{}\",\"previewFingerprint\":\"{}\"}}\n",
            self.schema_version, self.rehearsal_id, self.preview_fingerprint
        )
    }

    fn parse_json(text: &str) -> Result<Self, RehearsalError> {
        let field = |name: &str| -> Result<String, RehearsalError> {
            let needle = format!("\"{name}\":");
            let start = text
                .find(&needle)
                .ok_or_else(|| invalid("rehearsal marker is missing a field"))?
                + needle.len();
            let rest = text[start..].trim_start();
            if name == "schemaVersion" {
                let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
                if digits.is_empty() {
                    return Err(invalid("rehearsal marker schemaVersion is unreadable"));
                }
                return Ok(digits);
            }
            let rest = rest
                .strip_prefix('"')
                .ok_or_else(|| invalid("rehearsal marker string field is unreadable"))?;
            let end = rest
                .find('"')
                .ok_or_else(|| invalid("rehearsal marker string field is unterminated"))?;
            Ok(rest[..end].to_string())
        };
        let schema_version: u32 = field("schemaVersion")?
            .parse()
            .map_err(|_| invalid("rehearsal marker schemaVersion is unreadable"))?;
        if schema_version != REHEARSAL_SCHEMA_VERSION {
            return Err(invalid("rehearsal marker schema version is not supported"));
        }
        let rehearsal_id = field("rehearsalId")?;
        check_rehearsal_id(&rehearsal_id)?;
        let preview_fingerprint = field("previewFingerprint")?;
        check_fingerprint(&preview_fingerprint, "marker previewFingerprint")?;
        Ok(Self {
            schema_version,
            rehearsal_id,
            preview_fingerprint,
        })
    }

    fn matches_plan(&self, plan: &RehearsalPlan) -> bool {
        self.schema_version == REHEARSAL_SCHEMA_VERSION
            && self.rehearsal_id == plan.rehearsal_id
            && self.preview_fingerprint == plan.preview_fingerprint
    }

    fn describe(&self) -> String {
        format!("{}@{}", self.rehearsal_id, self.preview_fingerprint)
    }
}

fn plan_describe(plan: &RehearsalPlan) -> String {
    format!("{}@{}", plan.rehearsal_id, plan.preview_fingerprint)
}

/// Reads the rehearsal marker claiming `destination_root`, when one
/// is present. A missing destination or marker reads as `None`;
/// a present but unreadable marker is a typed error, never a guess.
pub fn rehearsal_authority(
    destination_root: &Path,
) -> Result<Option<RehearsalMarker>, RehearsalError> {
    let path = destination_root.join(REHEARSAL_MARKER_FILE);
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(RehearsalMarker::parse_json(&text)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_at(&path, &error)),
    }
}

/// Acquires (or re-acquires, on resume) the writer lease for one
/// rehearsal ref, conditionally on the observed snapshot.
async fn acquire_rehearsal_lease<S>(
    store: &S,
    plan: &RehearsalPlan,
    ref_name: &str,
) -> Result<WriterLease, RehearsalError>
where
    S: OperationStore + ?Sized,
{
    let expected = store.current_writer(&plan.source_key, ref_name).await?;
    Ok(store
        .acquire_writer(&plan.source_key, ref_name, &plan.writer_id, expected, 0)
        .await?)
}
