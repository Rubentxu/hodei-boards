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

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use crate::journal::{
    canonical_source_key, check_actor, payload_hash, ConfirmOperation, ObservedOutcome,
    OpStoreError, OperationState, OperationStore, PrepareOperation, SourceProfile, WriterLease,
};

/// Schema version of the rehearsal marker written into a destination.
pub const REHEARSAL_SCHEMA_VERSION: u32 = 1;

/// Marker file claiming rehearsal authority inside a destination.
pub const REHEARSAL_MARKER_FILE: &str = ".hodei-rehearsal.json";

/// Scratch suffix for the sibling temporary file a copy lands on
/// before its atomic rename into place.
const REHEARSAL_TMP_SUFFIX: &str = ".hodei-rehearsal-tmp";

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

/// Journal ref under which apply operations for one rehearsal are
/// chained: `rehearsal/<rehearsalId>`. Each apply confirmation
/// advances the ref to the element fingerprint, so the confirmed
/// head always names the last applied element.
#[must_use]
pub fn rehearsal_apply_ref(rehearsal_id: &str) -> String {
    format!("rehearsal/{rehearsal_id}")
}

/// Journal ref under which revert operations for one rehearsal are
/// chained: `rehearsal/<rehearsalId>/revert`.
#[must_use]
pub fn rehearsal_revert_ref(rehearsal_id: &str) -> String {
    format!("rehearsal/{rehearsal_id}/revert")
}

/// Deterministic idempotency key of the apply operation for one
/// plan element: `rehearsal:<id>:apply:<index>:<fingerprint[:12]>`.
/// Operators consult the journal by this key after an interruption.
#[must_use]
pub fn rehearsal_apply_key(rehearsal_id: &str, index: usize, fingerprint: &str) -> String {
    format!(
        "rehearsal:{rehearsal_id}:apply:{index:04}:{}",
        &fingerprint[..fingerprint.len().min(12)]
    )
}

/// Deterministic idempotency key of the revert operation for one
/// plan element: `rehearsal:<id>:revert:<index>:<fingerprint[:12]>`.
#[must_use]
pub fn rehearsal_revert_key(rehearsal_id: &str, index: usize, fingerprint: &str) -> String {
    format!(
        "rehearsal:{rehearsal_id}:revert:{index:04}:{}",
        &fingerprint[..fingerprint.len().min(12)]
    )
}

fn apply_payload(plan: &RehearsalPlan, element: &RehearsalElement) -> Vec<u8> {
    format!(
        "apply\n{}\n{}\n{}",
        element.path, element.fingerprint, plan.preview_fingerprint
    )
    .into_bytes()
}

fn revert_payload(plan: &RehearsalPlan, element: &RehearsalElement) -> Vec<u8> {
    format!(
        "revert\n{}\n{}\n{}",
        element.path, element.fingerprint, plan.preview_fingerprint
    )
    .into_bytes()
}

/// Lexically resolves `.`/`..` against the current directory for
/// nesting checks, without touching the filesystem.
fn normalized_absolute(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut result = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}

fn ensure_trees_disjoint(
    source_root: &Path,
    destination_root: &Path,
) -> Result<(), RehearsalError> {
    let source = normalized_absolute(source_root);
    let destination = normalized_absolute(destination_root);
    if source == destination {
        return Err(RehearsalError::SourceEqualsDestination);
    }
    if destination.starts_with(&source) {
        return Err(RehearsalError::DestinationInsideSource);
    }
    if source.starts_with(&destination) {
        return Err(RehearsalError::SourceInsideDestination);
    }
    Ok(())
}

fn join_relative(root: &Path, relative: &str) -> PathBuf {
    let mut target = root.to_path_buf();
    for segment in relative.split('/') {
        target.push(segment);
    }
    target
}

fn forward_relative(base: &Path, path: &Path) -> String {
    path.strip_prefix(base)
        .map(|relative| {
            relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        })
        .unwrap_or_else(|_| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

/// Fingerprint of the file at `path`, or `None` when it is absent.
fn file_fingerprint(path: &Path) -> Result<Option<String>, RehearsalError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(payload_hash(&bytes))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io_at(path, &error)),
    }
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

/// Ensures the destination marker names this plan, writing it when
/// the rehearsal claims the destination for the first time.
fn ensure_marker(destination_root: &Path, plan: &RehearsalPlan) -> Result<(), RehearsalError> {
    match rehearsal_authority(destination_root)? {
        Some(marker) if marker.matches_plan(plan) => Ok(()),
        Some(marker) => Err(RehearsalError::MarkerMismatch {
            expected: plan_describe(plan),
            actual: marker.describe(),
        }),
        None => {
            let marker = RehearsalMarker {
                schema_version: REHEARSAL_SCHEMA_VERSION,
                rehearsal_id: plan.rehearsal_id.clone(),
                preview_fingerprint: plan.preview_fingerprint.clone(),
            };
            let path = destination_root.join(REHEARSAL_MARKER_FILE);
            std::fs::write(&path, marker.render_json()).map_err(|error| io_at(&path, &error))
        }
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

/// Copies one element from source to destination through a sibling
/// temporary file and rename, verifying the pinned fingerprint of
/// the source bytes before anything is written and of the placed
/// bytes afterwards.
fn copy_element(
    source_root: &Path,
    destination_root: &Path,
    element: &RehearsalElement,
) -> Result<(), RehearsalError> {
    let source_path = join_relative(source_root, &element.path);
    let bytes = std::fs::read(&source_path).map_err(|error| io_at(&source_path, &error))?;
    if payload_hash(&bytes) != element.fingerprint {
        return Err(RehearsalError::SourceDrift {
            path: element.path.clone(),
        });
    }
    let destination_path = join_relative(destination_root, &element.path);
    if let Some(parent) = destination_path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| io_at(parent, &error))?;
    }
    let mut tmp_name = destination_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    tmp_name.push_str(REHEARSAL_TMP_SUFFIX);
    let tmp_path = destination_path.with_file_name(tmp_name);
    let placed = std::fs::write(&tmp_path, &bytes)
        .and_then(|()| std::fs::rename(&tmp_path, &destination_path));
    if let Err(error) = placed {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(io_at(&destination_path, &error));
    }
    if file_fingerprint(&destination_path)?.as_deref() != Some(element.fingerprint.as_str()) {
        return Err(RehearsalError::ElementConflict {
            path: element.path.clone(),
        });
    }
    Ok(())
}

/// Options for one [`apply_rehearsal`] call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ApplyOptions {
    /// Rehearsal interruption seam: stop after this many *newly*
    /// confirmed elements in this call and report the remainder as
    /// pending, exactly as a crash between elements would leave
    /// them. `None` (the default) runs to completion. This exists
    /// so an interruption can be rehearsed and resumed on purpose;
    /// a real crash at any point between elements lands in the same
    /// resumable state.
    pub interrupt_after_new: Option<usize>,
}

/// How one element was settled by an apply call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyEntryStatus {
    /// Copied and confirmed by this call.
    Applied,
    /// Already confirmed by an earlier call; replayed, not recopied.
    AlreadyConfirmed,
    /// Left prepared/indeterminate by an earlier interruption and
    /// reconciled against the destination bytes by this call.
    Reconciled,
}

impl ApplyEntryStatus {
    /// Stable machine-readable name of this status.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::AlreadyConfirmed => "already-confirmed",
            Self::Reconciled => "reconciled",
        }
    }
}

/// Per-element outcome of an apply call, in plan order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyEntry {
    /// Plan-relative element path.
    pub path: String,
    /// How the element was settled.
    pub status: ApplyEntryStatus,
}

/// Outcome of one [`apply_rehearsal`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyReport {
    /// Rehearsal identity applied.
    pub rehearsal_id: String,
    /// Preview fingerprint the plan was taken from.
    pub preview_fingerprint: String,
    /// Elements settled by this call, in plan order. Empty past the
    /// interruption point.
    pub entries: Vec<ApplyEntry>,
    /// Whether this call stopped early at the interruption seam.
    pub interrupted: bool,
    /// Elements not yet settled when the call stopped.
    pub remaining: usize,
}

impl ApplyReport {
    /// Whether every planned element is confirmed applied.
    #[must_use]
    pub fn completed(&self) -> bool {
        self.remaining == 0 && !self.interrupted
    }

    /// Deterministic plain-text form of this report.
    #[must_use]
    pub fn render_plain(&self) -> String {
        let mut text = format!(
            "Rehearsal {}@{}: {} settled, {} remaining{}\n",
            self.rehearsal_id,
            self.preview_fingerprint,
            self.entries.len(),
            self.remaining,
            if self.interrupted {
                " (interrupted)"
            } else {
                ""
            }
        );
        for entry in &self.entries {
            text.push_str(&format!("  {} {}\n", entry.path, entry.status.as_str()));
        }
        text
    }
}

/// Applies `plan` from `source_root` to the rehearsal destination
/// `destination_root`, element by element through the journal.
///
/// The destination is created when absent and claimed with the
/// rehearsal marker; the source is only read. Each element is
/// prepared under its deterministic key, copied only after its
/// source bytes re-verify against the pinned fingerprint, and
/// confirmed with the element fingerprint advancing the rehearsal
/// ref. Re-running after an interruption (including after the
/// store was closed and reopened) replays confirmed elements
/// without copying them again, reconciles prepared ones against the
/// bytes actually present, and applies only what is missing, so no
/// element is ever duplicated. A confirmed element whose
/// destination bytes were altered afterwards fails closed with
/// [`RehearsalError::ElementConflict`] instead of being silently
/// overwritten; [`compare_rehearsal`] names that drift and
/// [`revert_rehearsal`] preserves it.
///
/// # Errors
///
/// Returns a typed [`RehearsalError`]: invalid plans, unsafe tree
/// nesting, marker mismatches, source drift, element conflicts,
/// filesystem failures and journal refusals (including a fenced
/// writer) are all reported, never panicked on.
pub async fn apply_rehearsal<S>(
    store: &S,
    plan: &RehearsalPlan,
    source_root: &Path,
    destination_root: &Path,
    options: &ApplyOptions,
) -> Result<ApplyReport, RehearsalError>
where
    S: OperationStore + ?Sized,
{
    plan.validate()?;
    if !source_root.is_dir() {
        return Err(invalid("source root must be an existing directory"));
    }
    ensure_trees_disjoint(source_root, destination_root)?;
    std::fs::create_dir_all(destination_root).map_err(|error| io_at(destination_root, &error))?;
    ensure_marker(destination_root, plan)?;
    let ref_name = rehearsal_apply_ref(&plan.rehearsal_id);
    let lease = acquire_rehearsal_lease(store, plan, &ref_name).await?;
    if options.interrupt_after_new == Some(0) {
        return Ok(ApplyReport {
            rehearsal_id: plan.rehearsal_id.clone(),
            preview_fingerprint: plan.preview_fingerprint.clone(),
            entries: Vec::new(),
            interrupted: true,
            remaining: plan.elements.len(),
        });
    }
    let mut entries: Vec<ApplyEntry> = Vec::new();
    let mut newly = 0usize;
    for (index, element) in plan.elements.iter().enumerate() {
        let key = rehearsal_apply_key(&plan.rehearsal_id, index, &element.fingerprint);
        let destination_path = join_relative(destination_root, &element.path);
        let existing = store.get(&key).await?;
        let status =
            match existing.as_ref().map(|record| record.state) {
                Some(OperationState::Confirmed) => {
                    if file_fingerprint(&destination_path)?.as_deref()
                        != Some(element.fingerprint.as_str())
                    {
                        return Err(RehearsalError::ElementConflict {
                            path: element.path.clone(),
                        });
                    }
                    ApplyEntryStatus::AlreadyConfirmed
                }
                Some(OperationState::Failed) => {
                    return Err(RehearsalError::ElementConflict {
                        path: element.path.clone(),
                    });
                }
                Some(OperationState::Prepared) | Some(OperationState::Indeterminate) => {
                    let was_prepared =
                        existing.map(|record| record.state) == Some(OperationState::Prepared);
                    if file_fingerprint(&destination_path)?.as_deref()
                        != Some(element.fingerprint.as_str())
                    {
                        copy_element(source_root, destination_root, element)?;
                    }
                    if was_prepared {
                        let record = store.get(&key).await?.ok_or_else(|| {
                            RehearsalError::ElementConflict {
                                path: element.path.clone(),
                            }
                        })?;
                        store
                            .confirm_and_enqueue_audit(
                                ConfirmOperation {
                                    idempotency_key: key.clone(),
                                    writer_id: plan.writer_id.clone(),
                                    generation: lease.generation,
                                    confirmed_commit: element.fingerprint.clone(),
                                    confirmed_ref_value: element.fingerprint.clone(),
                                    expected_old_ref_value: record.expected_old_ref_value.clone(),
                                },
                                None,
                            )
                            .await?;
                    } else {
                        store
                            .reconcile(
                                &key,
                                ObservedOutcome::Present {
                                    confirmed_commit: element.fingerprint.clone(),
                                    confirmed_ref_value: element.fingerprint.clone(),
                                },
                            )
                            .await?;
                    }
                    newly += 1;
                    ApplyEntryStatus::Reconciled
                }
                None => {
                    let source_path = join_relative(source_root, &element.path);
                    let source_bytes =
                        std::fs::read(&source_path).map_err(|error| io_at(&source_path, &error))?;
                    if payload_hash(&source_bytes) != element.fingerprint {
                        return Err(RehearsalError::SourceDrift {
                            path: element.path.clone(),
                        });
                    }
                    let expected_old = store.confirmed_head(&plan.source_key, &ref_name).await?;
                    store
                        .prepare_and_enqueue_audit(
                            PrepareOperation {
                                idempotency_key: key.clone(),
                                source_key: plan.source_key.clone(),
                                ref_name: ref_name.clone(),
                                payload: apply_payload(plan, element),
                                profile: SourceProfile::ServiceManaged,
                                expected_old_ref_value: expected_old.clone(),
                                writer_id: plan.writer_id.clone(),
                                generation: lease.generation,
                            },
                            None,
                        )
                        .await?;
                    copy_element(source_root, destination_root, element)?;
                    store
                        .confirm_and_enqueue_audit(
                            ConfirmOperation {
                                idempotency_key: key.clone(),
                                writer_id: plan.writer_id.clone(),
                                generation: lease.generation,
                                confirmed_commit: element.fingerprint.clone(),
                                confirmed_ref_value: element.fingerprint.clone(),
                                expected_old_ref_value: expected_old,
                            },
                            None,
                        )
                        .await?;
                    newly += 1;
                    ApplyEntryStatus::Applied
                }
            };
        entries.push(ApplyEntry {
            path: element.path.clone(),
            status,
        });
        if options.interrupt_after_new == Some(newly)
            && newly > 0
            && index + 1 < plan.elements.len()
        {
            return Ok(ApplyReport {
                rehearsal_id: plan.rehearsal_id.clone(),
                preview_fingerprint: plan.preview_fingerprint.clone(),
                entries,
                interrupted: true,
                remaining: plan.elements.len() - index - 1,
            });
        }
    }
    Ok(ApplyReport {
        rehearsal_id: plan.rehearsal_id.clone(),
        preview_fingerprint: plan.preview_fingerprint.clone(),
        entries,
        interrupted: false,
        remaining: 0,
    })
}

/// Per-element comparison outcome against a rehearsal destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComparisonStatus {
    /// Destination bytes hash to the planned fingerprint.
    Matched,
    /// No file exists at the planned path.
    Missing,
    /// A file exists but its bytes differ from the plan.
    Mismatch {
        /// Fingerprint pinned by the plan.
        expected: String,
        /// Fingerprint observed in the destination.
        actual: String,
    },
}

impl ComparisonStatus {
    /// Stable machine-readable name of this status.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Matched => "matched",
            Self::Missing => "missing",
            Self::Mismatch { .. } => "mismatch",
        }
    }
}

/// Comparison of one planned element against the destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComparisonEntry {
    /// Plan-relative element path.
    pub path: String,
    /// Observed outcome.
    pub status: ComparisonStatus,
}

/// Full comparison of a plan against a rehearsal destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RehearsalComparison {
    /// Rehearsal identity compared.
    pub rehearsal_id: String,
    /// Per-element outcomes in plan order.
    pub entries: Vec<ComparisonEntry>,
    /// Files present in the destination that the plan does not
    /// name (the rehearsal marker itself excluded), sorted.
    pub extras: Vec<String>,
}

impl RehearsalComparison {
    /// Whether the destination matches the plan exactly: every
    /// element matched and nothing extra is present.
    #[must_use]
    pub fn matches_plan(&self) -> bool {
        self.extras.is_empty()
            && self
                .entries
                .iter()
                .all(|entry| entry.status == ComparisonStatus::Matched)
    }

    /// Deterministic plain-text form of this comparison.
    #[must_use]
    pub fn render_plain(&self) -> String {
        let mut text = format!(
            "Rehearsal {} comparison: {} ({} extras)\n",
            self.rehearsal_id,
            if self.matches_plan() {
                "matches plan"
            } else {
                "differs from plan"
            },
            self.extras.len()
        );
        for entry in &self.entries {
            match &entry.status {
                ComparisonStatus::Matched => {
                    text.push_str(&format!("  {} matched\n", entry.path));
                }
                ComparisonStatus::Missing => {
                    text.push_str(&format!("  {} missing\n", entry.path));
                }
                ComparisonStatus::Mismatch { expected, actual } => {
                    text.push_str(&format!(
                        "  {} mismatch expected={} actual={}\n",
                        entry.path, expected, actual
                    ));
                }
            }
        }
        for extra in &self.extras {
            text.push_str(&format!("  {extra} extra\n"));
        }
        text
    }
}

fn collect_destination_files(root: &Path) -> Result<BTreeSet<String>, RehearsalError> {
    let mut found = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let entries = std::fs::read_dir(&directory).map_err(|error| io_at(&directory, &error))?;
        for entry in entries {
            let entry = entry.map_err(|error| io_at(&directory, &error))?;
            let path = entry.path();
            let metadata =
                std::fs::symlink_metadata(&path).map_err(|error| io_at(&path, &error))?;
            if metadata.is_dir() {
                stack.push(path);
            } else {
                found.insert(forward_relative(root, &path));
            }
        }
    }
    Ok(found)
}

/// Compares `plan` against the bytes actually present in
/// `destination_root`, element by element, and names every extra
/// file the plan does not account for. IDs, states and relations
/// ride inside the element bytes, so fingerprint equality per
/// element is the comparison; semantic readers (task, decision and
/// document loaders) can then be run over the destination and must
/// observe the same records as over the source.
///
/// # Errors
///
/// Returns a typed [`RehearsalError`] for invalid plans, a missing
/// destination directory, or filesystem failures while walking.
pub fn compare_rehearsal(
    plan: &RehearsalPlan,
    destination_root: &Path,
) -> Result<RehearsalComparison, RehearsalError> {
    plan.validate()?;
    if !destination_root.is_dir() {
        return Err(invalid("destination root must be an existing directory"));
    }
    let mut entries = Vec::with_capacity(plan.elements.len());
    let planned: BTreeSet<&str> = plan.elements.iter().map(|e| e.path.as_str()).collect();
    for element in &plan.elements {
        let path = join_relative(destination_root, &element.path);
        let status = match file_fingerprint(&path)? {
            None => ComparisonStatus::Missing,
            Some(actual) if actual == element.fingerprint => ComparisonStatus::Matched,
            Some(actual) => ComparisonStatus::Mismatch {
                expected: element.fingerprint.clone(),
                actual,
            },
        };
        entries.push(ComparisonEntry {
            path: element.path.clone(),
            status,
        });
    }
    let present = collect_destination_files(destination_root)?;
    let extras: Vec<String> = present
        .iter()
        .filter(|path| path.as_str() != REHEARSAL_MARKER_FILE && !planned.contains(path.as_str()))
        .cloned()
        .collect();
    Ok(RehearsalComparison {
        rehearsal_id: plan.rehearsal_id.clone(),
        entries,
        extras,
    })
}

/// How one element was settled by a revert.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevertOutcome {
    /// The placed file still matched the plan and was removed.
    Removed,
    /// The file was written after applying (test write): preserved
    /// byte for byte and never deleted by the revert.
    PreservedModified,
    /// No file remained at the planned path.
    AlreadyAbsent,
}

impl RevertOutcome {
    /// Stable machine-readable name of this outcome.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Removed => "removed",
            Self::PreservedModified => "preserved-modified",
            Self::AlreadyAbsent => "already-absent",
        }
    }
}

/// Per-element outcome of a revert, in plan order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevertEntry {
    /// Plan-relative element path.
    pub path: String,
    /// Observed outcome.
    pub outcome: RevertOutcome,
}

/// Outcome of one [`revert_rehearsal`] call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevertReport {
    /// Rehearsal identity reverted.
    pub rehearsal_id: String,
    /// Per-element outcomes in plan order.
    pub entries: Vec<RevertEntry>,
    /// Whether the destination marker was removed, leaving the
    /// source as the single active authority.
    pub marker_removed: bool,
}

impl RevertReport {
    /// Deterministic plain-text form of this report.
    #[must_use]
    pub fn render_plain(&self) -> String {
        let mut text = format!(
            "Rehearsal {} reverted (marker {})\n",
            self.rehearsal_id,
            if self.marker_removed {
                "removed"
            } else {
                "kept"
            }
        );
        for entry in &self.entries {
            text.push_str(&format!("  {} {}\n", entry.path, entry.outcome.as_str()));
        }
        text
    }
}

/// Removes one placed file and prunes now-empty parent directories
/// up to (but never including) the destination root.
fn remove_placed_file(destination_root: &Path, path: &Path) -> Result<(), RehearsalError> {
    std::fs::remove_file(path).map_err(|error| io_at(path, &error))?;
    let mut parent = path.parent().map(Path::to_path_buf);
    while let Some(directory) = parent {
        if directory == destination_root || !directory.starts_with(destination_root) {
            break;
        }
        if std::fs::remove_dir(&directory).is_err() {
            break;
        }
        parent = directory.parent().map(Path::to_path_buf);
    }
    Ok(())
}

/// Reverts a rehearsal from `destination_root`, preserving every
/// write made after applying.
///
/// The destination must carry this plan's marker; without one the
/// call fails with [`RehearsalError::DestinationNotRehearsal`], so
/// a second revert (or a revert of a tree that never was a trial)
/// cannot delete anything. Each planned element is journaled under
/// its revert key, then settled by observation: a file that still
/// hashes to the plan is removed (and its empty parents pruned), a
/// file written after applying is preserved byte for byte, and a
/// missing file is already absent. Files the plan does not name —
/// test writes included — are never touched. Once every element is
/// settled the marker is removed, leaving exactly one active
/// authority (the untouched source). A revert interrupted midway
/// keeps its marker, so re-running it resumes where it stopped;
/// already-confirmed revert entries are reported from observation
/// and never re-delete anything.
///
/// # Errors
///
/// Returns a typed [`RehearsalError`] for invalid plans, missing or
/// mismatched markers, filesystem failures and journal refusals.
pub async fn revert_rehearsal<S>(
    store: &S,
    plan: &RehearsalPlan,
    destination_root: &Path,
) -> Result<RevertReport, RehearsalError>
where
    S: OperationStore + ?Sized,
{
    plan.validate()?;
    let marker =
        rehearsal_authority(destination_root)?.ok_or(RehearsalError::DestinationNotRehearsal)?;
    if !marker.matches_plan(plan) {
        return Err(RehearsalError::MarkerMismatch {
            expected: plan_describe(plan),
            actual: marker.describe(),
        });
    }
    let ref_name = rehearsal_revert_ref(&plan.rehearsal_id);
    let lease = acquire_rehearsal_lease(store, plan, &ref_name).await?;
    let mut entries: Vec<RevertEntry> = Vec::with_capacity(plan.elements.len());
    for (index, element) in plan.elements.iter().enumerate() {
        let key = rehearsal_revert_key(&plan.rehearsal_id, index, &element.fingerprint);
        let destination_path = join_relative(destination_root, &element.path);
        let existing = store.get(&key).await?;
        let state = existing.as_ref().map(|record| record.state);
        let observed = file_fingerprint(&destination_path)?;
        let still_planned = observed.as_deref() == Some(element.fingerprint.as_str());
        let outcome = match state {
            // Replay of a settled revert never deletes again: what
            // is there now is either gone or a later write.
            Some(OperationState::Confirmed) | Some(OperationState::Failed) => {
                if observed.is_none() {
                    RevertOutcome::AlreadyAbsent
                } else {
                    RevertOutcome::PreservedModified
                }
            }
            _ => {
                let expected_old = match &existing {
                    Some(record) => record.expected_old_ref_value.clone(),
                    None => {
                        let head = store.confirmed_head(&plan.source_key, &ref_name).await?;
                        store
                            .prepare_and_enqueue_audit(
                                PrepareOperation {
                                    idempotency_key: key.clone(),
                                    source_key: plan.source_key.clone(),
                                    ref_name: ref_name.clone(),
                                    payload: revert_payload(plan, element),
                                    profile: SourceProfile::ServiceManaged,
                                    expected_old_ref_value: head.clone(),
                                    writer_id: plan.writer_id.clone(),
                                    generation: lease.generation,
                                },
                                None,
                            )
                            .await?;
                        head
                    }
                };
                let outcome = if observed.is_none() {
                    RevertOutcome::AlreadyAbsent
                } else if still_planned {
                    remove_placed_file(destination_root, &destination_path)?;
                    RevertOutcome::Removed
                } else {
                    RevertOutcome::PreservedModified
                };
                let reverted_ref = format!("reverted-{}", element.fingerprint);
                if state == Some(OperationState::Indeterminate) {
                    match outcome {
                        RevertOutcome::AlreadyAbsent => {
                            store.reconcile(&key, ObservedOutcome::Absent).await?;
                        }
                        _ => {
                            store
                                .reconcile(
                                    &key,
                                    ObservedOutcome::Present {
                                        confirmed_commit: element.fingerprint.clone(),
                                        confirmed_ref_value: reverted_ref.clone(),
                                    },
                                )
                                .await?;
                        }
                    }
                } else {
                    store
                        .confirm_and_enqueue_audit(
                            ConfirmOperation {
                                idempotency_key: key.clone(),
                                writer_id: plan.writer_id.clone(),
                                generation: lease.generation,
                                confirmed_commit: element.fingerprint.clone(),
                                confirmed_ref_value: reverted_ref,
                                expected_old_ref_value: expected_old,
                            },
                            None,
                        )
                        .await?;
                }
                outcome
            }
        };
        entries.push(RevertEntry {
            path: element.path.clone(),
            outcome,
        });
    }
    let marker_path = destination_root.join(REHEARSAL_MARKER_FILE);
    std::fs::remove_file(&marker_path).map_err(|error| io_at(&marker_path, &error))?;
    Ok(RevertReport {
        rehearsal_id: plan.rehearsal_id.clone(),
        entries,
        marker_removed: true,
    })
}
