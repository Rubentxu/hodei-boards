//! Durable operations (HDB-189): confirmation profiles,
//! journal states and store error, preparation and
//! confirmation requests and records, observed outcomes
//! and the conserved queued copy. Extracted verbatim from
//! `journal`; persistence transitions stay behind the
//! `OperationStore` contract in the facade.

use std::fmt;
use std::path::PathBuf;

use super::identity::{
    canonical_source_key, check_actor, check_key, check_ref_value, invalid, payload_hash,
};

/// Where an operation's confirmation becomes durable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceProfile {
    /// Confirmation is the conditional update of the external remote ref:
    /// the update succeeds only when the remote still holds the expected
    /// old value. Boards records the outcome; it does not become the
    /// authority, and no authority change happens automatically.
    ExternalRemote,
    /// Confirmation is the advance of the service-managed durable ref;
    /// publishing that revision to any external remote is a separate step
    /// (`publication_state`) performed after confirmation.
    ServiceManaged,
}

impl SourceProfile {
    /// Stable storage representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ExternalRemote => "external-remote",
            Self::ServiceManaged => "service-managed",
        }
    }

    /// Parses the storage representation.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "external-remote" => Some(Self::ExternalRemote),
            "service-managed" => Some(Self::ServiceManaged),
            _ => None,
        }
    }
}

impl fmt::Display for SourceProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Journal state of one operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperationState {
    /// Prepared durably; the canonical effect is not yet confirmed.
    Prepared,
    /// The canonical revision was confirmed at the declared profile point.
    Confirmed,
    /// The operation conclusively did not apply.
    Failed,
    /// A crash window left the outcome unknown; reconciliation decides.
    Indeterminate,
}

impl OperationState {
    /// Stable storage representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Confirmed => "confirmed",
            Self::Failed => "failed",
            Self::Indeterminate => "indeterminate",
        }
    }

    /// Parses the storage representation.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "prepared" => Some(Self::Prepared),
            "confirmed" => Some(Self::Confirmed),
            "failed" => Some(Self::Failed),
            "indeterminate" => Some(Self::Indeterminate),
            _ => None,
        }
    }

    /// Whether the state still allows a successor writer to take over.
    #[must_use]
    pub const fn is_unresolved(self) -> bool {
        matches!(self, Self::Prepared | Self::Indeterminate)
    }
}

impl fmt::Display for OperationState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Failure of an operation-store call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpStoreError {
    /// Input does not satisfy the journal contract.
    InvalidInput(&'static str),
    /// The same identity already exists with a different payload/content.
    PayloadMismatch {
        /// Idempotency or event identity that collided.
        key: String,
    },
    /// No operation or receipt exists under the given key.
    NotFound {
        /// Identity that was looked up.
        key: String,
    },
    /// The caller's writer generation is not the current lease generation.
    StaleGeneration {
        /// Expected (current) generation.
        current: i64,
        /// Generation the caller presented.
        presented: i64,
    },
    /// No writer lease exists for the source and ref.
    NoWriter {
        /// Canonical source HRN.
        source_key: String,
        /// Ref under coordination.
        ref_name: String,
    },
    /// A successor cannot take over while effects are unresolved.
    UnresolvedEffects {
        /// Unresolved operations blocking succession.
        count: usize,
    },
    /// The expected lease snapshot no longer matches the durable
    /// lease: another writer acquired or renewed it first. The
    /// acquisition loses fail-closed instead of minting a second
    /// live generation.
    LeaseContended {
        /// Holder of the current lease, when one exists.
        holder_subject: Option<String>,
        /// Generation of the current lease (0 when none exists).
        generation: i64,
        /// Durable lease expiry of the current lease (0 when unknown).
        lease_expires_at_unix: i64,
    },
    /// The expected old ref value does not match the confirmed head.
    StaleRef {
        /// Confirmed head observed by the store, when one exists.
        current: Option<String>,
    },
    /// The operation is not in a state that allows this transition.
    InvalidTransition {
        /// Operation identity.
        key: String,
        /// State the operation is in.
        state: OperationState,
    },
    /// The operation predates payload conservation (or its body was
    /// otherwise never stored): only its hash survives, which cannot
    /// reproduce the payload, so re-emission refuses to guess.
    MissingPayload {
        /// Operation identity whose body is missing.
        key: String,
    },
    /// The queued destination does not match the authority the caller
    /// presented (source, ref or profile differ), so nothing is emitted.
    AuthorityMismatch {
        /// Operation identity.
        key: String,
        /// Authority presented by the caller (`source ref profile`).
        expected: String,
        /// Authority recorded in the queued operation.
        actual: String,
    },
    /// The local-state path lies inside the canonical backlog tree.
    InsideCanonicalTree(PathBuf),
    /// The hosted PostgreSQL schema is not at the version this build
    /// requires (missing, behind, or a migration was left incomplete):
    /// the runtime refuses to open or write instead of guessing.
    /// `found_version` is 0 when no version row exists.
    SchemaNotReady {
        /// Schema version recorded in the database (0 when absent).
        found_version: i32,
        /// Schema version this build requires.
        expected_version: i32,
    },
    /// A recorded migration checksum no longer matches the migration
    /// this build would apply: the database was migrated by different
    /// code (or edited by hand), so further DDL and writes refuse.
    MigrationChecksumMismatch {
        /// Migration version whose checksum diverged.
        version: i32,
    },
    /// The journal's confirmed revision for a source/ref does not
    /// match the project revision the caller bound as the common
    /// cut (HDB-292): the journal was restored to a different point
    /// than the Git/files tree (or never confirmed one), so runtime
    /// writes refuse even though PostgreSQL itself responds.
    RevisionDiscordant {
        /// Canonical source HRN under coordination.
        source_key: String,
        /// Ref under coordination.
        ref_name: String,
        /// Project commit the common cut bound.
        expected_commit: Option<String>,
        /// Confirmed commit recorded in the journal, when one exists.
        found_commit: Option<String>,
        /// Project ref value the common cut bound.
        expected_ref_value: Option<String>,
        /// Confirmed ref value recorded in the journal.
        found_ref_value: Option<String>,
    },
    /// The presented hosted journal cursor is malformed, tampered,
    /// or bound to another source or ref. The failure is uniform:
    /// it carries no source, ref or sequence, and nothing was read.
    InvalidJournalCursor,
    /// The presented hosted journal cursor precedes the retained
    /// window, so events it had not consumed are no longer held:
    /// the caller must resynchronize from a full snapshot. The
    /// refused read discarded nothing.
    JournalCursorExpired {
        /// First sequence still retained for the requested scope.
        earliest_available: u64,
    },
    /// A hosted journal checkpoint did not verify against the
    /// retained log (HDB-391): publishing the cut was refused, so
    /// the previous published cut and every retained event stayed
    /// exactly as they were.
    JournalCheckpointVerificationFailed {
        /// Canonical source HRN of the refused checkpoint.
        source_key: String,
        /// Ref under coordination of the refused checkpoint.
        ref_name: String,
        /// Sequence the refused checkpoint named.
        sequence: u64,
    },
    /// The SQL backend failed.
    Backend(String),
}

impl fmt::Display for OpStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(field) => write!(f, "invalid {field}"),
            Self::PayloadMismatch { key } => {
                write!(f, "identity {key} already exists with different payload")
            }
            Self::NotFound { key } => write!(f, "no operation or receipt for {key}"),
            Self::StaleGeneration { current, presented } => write!(
                f,
                "stale writer generation: current {current}, presented {presented}"
            ),
            Self::NoWriter {
                source_key,
                ref_name,
            } => write!(f, "no writer lease for {source_key} ref {ref_name}"),
            Self::UnresolvedEffects { count } => {
                write!(f, "{count} unresolved operation(s) block writer succession")
            }
            Self::LeaseContended {
                generation,
                lease_expires_at_unix,
                ..
            } => write!(
                f,
                "writer lease moved first (generation {generation}, lease expires at {lease_expires_at_unix})"
            ),
            Self::StaleRef { current } => {
                write!(
                    f,
                    "expected old ref value does not match confirmed head {current:?}"
                )
            }
            Self::InvalidTransition { key, state } => {
                write!(
                    f,
                    "operation {key} in state {state} cannot take this transition"
                )
            }
            Self::MissingPayload { key } => write!(
                f,
                "operation {key} has no conserved payload body, only its hash"
            ),
            Self::AuthorityMismatch {
                key,
                expected,
                actual,
            } => write!(
                f,
                "operation {key} authority {actual} does not match presented {expected}"
            ),
            Self::InsideCanonicalTree(path) => {
                write!(
                    f,
                    "operational state path {} is inside the canonical tree",
                    path.display()
                )
            }
            Self::SchemaNotReady {
                found_version,
                expected_version,
            } => write!(
                f,
                "PostgreSQL schema version {found_version} does not match required version {expected_version}; run the migrator before serving writes"
            ),
            Self::MigrationChecksumMismatch { version } => write!(
                f,
                "recorded checksum for PostgreSQL schema migration {version} does not match this build; refusing to migrate or write"
            ),
            Self::RevisionDiscordant {
                source_key,
                ref_name,
                expected_commit,
                found_commit,
                expected_ref_value,
                found_ref_value,
            } => write!(
                f,
                "journal revision for {source_key} ref {ref_name} is discordant with the bound common cut: expected commit {expected_commit:?} ref {expected_ref_value:?}, found commit {found_commit:?} ref {found_ref_value:?}; refusing to write"
            ),
            Self::InvalidJournalCursor => write!(f, "invalid hosted journal cursor"),
            Self::JournalCursorExpired {
                earliest_available,
            } => write!(
                f,
                "hosted journal cursor precedes the retained window (earliest available sequence {earliest_available}); resynchronize required"
            ),
            Self::JournalCheckpointVerificationFailed {
                source_key,
                ref_name,
                sequence,
            } => write!(
                f,
                "hosted journal checkpoint at sequence {sequence} for {source_key} ref {ref_name} did not verify against the retained log; the previous cut stays published and nothing was purged"
            ),
            Self::Backend(message) => write!(f, "operation store backend failed: {message}"),
        }
    }
}

impl std::error::Error for OpStoreError {}

/// Request to journal a new operation (or replay an existing identity).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareOperation {
    /// Idempotency key: the operation identity.
    pub idempotency_key: String,
    /// Canonical source HRN (`BacklogSource` identity).
    pub source_key: String,
    /// Ref being mutated.
    pub ref_name: String,
    /// Operation payload. Its SHA-256 hash is the identity checked on
    /// replay, and the body itself is conserved with the operation so
    /// it can be reproduced after a restart until the receipt lands.
    pub payload: Vec<u8>,
    /// Where confirmation becomes durable for this source.
    pub profile: SourceProfile,
    /// Ref value the confirmation expects to replace (CAS base), if any.
    pub expected_old_ref_value: Option<String>,
    /// Writer claiming the lease generation.
    pub writer_id: String,
    /// Lease generation the writer believes it holds.
    pub generation: i64,
}

impl PrepareOperation {
    pub(crate) fn validate(&self) -> Result<String, OpStoreError> {
        check_key(&self.idempotency_key, "idempotencyKey")?;
        let source_key = canonical_source_key(&self.source_key)?;
        check_ref_value(&self.ref_name, "refName")?;
        check_actor(&self.writer_id, "writerId")?;
        if let Some(expected) = &self.expected_old_ref_value {
            check_ref_value(expected, "expectedOldRefValue")?;
        }
        if self.generation < 1 {
            return Err(invalid("generation must be >= 1"));
        }
        Ok(source_key)
    }
}

/// Durable journal record of one operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationRecord {
    /// Idempotency key.
    pub idempotency_key: String,
    /// Canonical source HRN.
    pub source_key: String,
    /// Ref being mutated.
    pub ref_name: String,
    /// SHA-256 of the payload presented at preparation.
    pub payload_hash: String,
    /// Declared confirmation profile.
    pub profile: SourceProfile,
    /// Current journal state.
    pub state: OperationState,
    /// Writer that prepared the operation.
    pub writer_id: String,
    /// Generation under which it was prepared.
    pub generation: i64,
    /// CAS base declared at preparation.
    pub expected_old_ref_value: Option<String>,
    /// Confirmed commit, once known.
    pub confirmed_commit: Option<String>,
    /// Confirmed ref value, once known.
    pub confirmed_ref_value: Option<String>,
    /// Failure or indeterminacy reason, once known.
    pub failure_reason: Option<String>,
    /// External publication state for the service-managed profile:
    /// `not-applicable`, `pending` or `published`.
    pub publication_state: String,
}

/// Identity check shared by the prepare replay paths of every profile.
///
/// A replay must present the same payload hash, source, ref, profile and
/// expected-old value that were persisted at preparation. Any difference
/// is the same `PayloadMismatch` a different payload raises, and it is
/// detected before any audit event from the rejected call is enqueued.
pub(crate) fn check_prepare_identity(
    existing: &OperationRecord,
    request: &PrepareOperation,
    source_key: &str,
    hash: &str,
) -> Result<(), OpStoreError> {
    let same = existing.payload_hash == hash
        && existing.source_key == source_key
        && existing.ref_name == request.ref_name
        && existing.profile == request.profile
        && existing.expected_old_ref_value == request.expected_old_ref_value;
    if same {
        Ok(())
    } else {
        Err(OpStoreError::PayloadMismatch {
            key: request.idempotency_key.clone(),
        })
    }
}

/// One operation with its conserved reproducible payload: the local
/// queue copy of a change.
///
/// The destination rides in the record (canonical source, ref, explicit
/// CAS base, profile, writer identity and generation); the body rides
/// beside it. Both were written in the transaction that prepared the
/// operation, so they survive or vanish together. A remote journal
/// keeping only the payload hash cannot substitute this copy: the hash
/// proves which body belongs to the operation, never replaces it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedOperation {
    /// The journaled operation (destination and state).
    pub record: OperationRecord,
    /// The original payload body, verbatim.
    pub payload: Vec<u8>,
}

impl QueuedOperation {
    /// Verifies the conserved body still hashes to the recorded
    /// identity. A mismatch means the local copy was corrupted or
    /// swapped; callers must refuse to emit it.
    pub fn verify_payload_hash(&self) -> Result<(), OpStoreError> {
        if payload_hash(&self.payload) == self.record.payload_hash {
            Ok(())
        } else {
            Err(OpStoreError::Backend(format!(
                "queued payload for {} does not match its recorded hash",
                self.record.idempotency_key
            )))
        }
    }
}

/// Attaches a stored body to its record, failing closed when the body
/// is absent (row written before payload conservation) or corrupt.
pub(crate) fn attach_payload(
    record: OperationRecord,
    payload: Option<Vec<u8>>,
) -> Result<QueuedOperation, OpStoreError> {
    let payload = payload.ok_or_else(|| OpStoreError::MissingPayload {
        key: record.idempotency_key.clone(),
    })?;
    let queued = QueuedOperation { record, payload };
    queued.verify_payload_hash()?;
    Ok(queued)
}

/// Request to confirm a prepared operation at its profile point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmOperation {
    /// Operation identity.
    pub idempotency_key: String,
    /// Writer presenting the confirmation.
    pub writer_id: String,
    /// Generation the writer believes it holds.
    pub generation: i64,
    /// Commit the confirmation points at.
    pub confirmed_commit: String,
    /// Ref value after the conditional update.
    pub confirmed_ref_value: String,
    /// CAS base; must equal the value declared at preparation.
    pub expected_old_ref_value: Option<String>,
}

impl ConfirmOperation {
    pub(crate) fn validate(&self) -> Result<(), OpStoreError> {
        check_key(&self.idempotency_key, "idempotencyKey")?;
        check_actor(&self.writer_id, "writerId")?;
        check_ref_value(&self.confirmed_commit, "confirmedCommit")?;
        check_ref_value(&self.confirmed_ref_value, "confirmedRefValue")?;
        if let Some(expected) = &self.expected_old_ref_value {
            check_ref_value(expected, "expectedOldRefValue")?;
        }
        Ok(())
    }
}

/// Outcome observed in the canonical source during reconciliation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObservedOutcome {
    /// The effect is present at this commit and ref value.
    Present {
        /// Commit observed in the canonical source.
        confirmed_commit: String,
        /// Ref value observed in the canonical source.
        confirmed_ref_value: String,
    },
    /// The effect is absent from the canonical source.
    Absent,
}
