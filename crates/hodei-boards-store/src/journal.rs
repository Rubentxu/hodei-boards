//! Durable operation journal, writer coordination and audit outbox.
//!
//! One operation identity (idempotency key) yields at most one observable
//! result: re-preparing the same key with the same payload hash, profile
//! and expected-old value replays the existing record, and the same key
//! with any of them different is rejected.
//! An operation moves `Prepared -> Confirmed | Failed | Indeterminate`;
//! `Indeterminate` exists for the window where a crash may have happened
//! after the canonical effect but before the journal knew. It is resolved
//! only by reconciliation against an observed outcome, never by guessing.
//!
//! No transition announces atomicity across Git and SQL: confirmation in
//! the journal records that the caller observed (or performed) the
//! conditional ref update; the journal and the Git ref are reconciled on
//! recovery instead of pretending they committed atomically.
//!
//! Offline conservation (HDB-74 / DIST-SYN2): preparation persists the
//! reproducible payload body together with its destination (source,
//! ref, explicit CAS base, writer identity and generation) in the same
//! transaction as the operation row, so a kill during the save leaves
//! both records or neither and a restart hands the original body and
//! destination back. The hash kept by a remote journal never replaces
//! this local queue copy: until the receipt is persisted, the local
//! copy is the one that can be re-emitted. [`push_queued`] is the push
//! parcours over these primitives: it consults the operation by its
//! idempotency key before emitting, revalidates identity, authority,
//! revision and generation, never re-emits an indeterminate operation
//! blindly, and persists the receipt through the ordinary confirm or
//! reconcile transitions.
//!
//! The rehearsal parcours (HDB-97 / DIST-MIG2, in
//! [`crate::rehearsal`]) builds on the same primitives to apply a
//! pinned import plan to a trial destination: one deterministic key
//! per element, prepare before the copy, confirm chaining the
//! rehearsal ref from element fingerprint to element fingerprint,
//! and reconciliation of a prepared element against the bytes
//! actually present when an interrupted run resumes. Reverting
//! journals its own keys and deletes only files that still hash to
//! the plan, so later writes survive and exactly one authority
//! (the untouched source) remains active.

use std::fmt;
use std::path::PathBuf;

use async_trait::async_trait;
use hodei_hrn::Hrn;
use sha2::{Digest, Sha256};

/// Maximum bytes accepted for an idempotency or audit event identity.
pub const MAX_KEY_LEN: usize = 512;
/// Maximum bytes accepted for a writer identity (a writer HRN may exceed
/// 256 bytes; this cap is the HRN maximum plus headroom, not a truncation).
pub const MAX_ACTOR_LEN: usize = 2048;
/// Maximum bytes accepted for a ref name or confirmed ref value.
pub const MAX_REF_LEN: usize = 1024;

/// Computes the lowercase hex SHA-256 payload hash stored per operation.
#[must_use]
pub fn payload_hash(payload: &[u8]) -> String {
    let digest = Sha256::digest(payload);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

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
            Self::Backend(message) => write!(f, "operation store backend failed: {message}"),
        }
    }
}

impl std::error::Error for OpStoreError {}

fn invalid(field: &'static str) -> OpStoreError {
    OpStoreError::InvalidInput(field)
}

pub(crate) fn check_key(key: &str, field: &'static str) -> Result<(), OpStoreError> {
    if key.is_empty() || key.len() > MAX_KEY_LEN || key.chars().any(char::is_control) {
        return Err(invalid(field));
    }
    Ok(())
}

pub(crate) fn check_ref_value(value: &str, field: &'static str) -> Result<(), OpStoreError> {
    if value.is_empty()
        || value.len() > MAX_REF_LEN
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(invalid(field));
    }
    Ok(())
}

pub(crate) fn check_actor(value: &str, field: &'static str) -> Result<(), OpStoreError> {
    if value.is_empty() || value.len() > MAX_ACTOR_LEN || value.chars().any(char::is_control) {
        return Err(invalid(field));
    }
    Ok(())
}

/// Validates and returns a canonical source HRN string verbatim.
///
/// The full canonical HRN is preserved even when it exceeds 256 bytes:
/// the 256-byte limits elsewhere in the product govern display names,
/// never resource identity.
pub fn canonical_source_key(value: &str) -> Result<String, OpStoreError> {
    let parsed = Hrn::parse(value).map_err(|_| invalid("sourceKey"))?;
    let canonical = parsed.canonical();
    if canonical != value {
        return Err(invalid("sourceKey must be canonical"));
    }
    Ok(canonical)
}

/// Current writer lease for one source and ref.
///
/// `generation` only increases: once a successor holds a higher
/// generation, the previous writer's operations are fenced out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriterLease {
    /// Canonical source HRN.
    pub source_key: String,
    /// Ref under coordination.
    pub ref_name: String,
    /// Writer identity holding the lease.
    pub writer_id: String,
    /// Fencing generation of this lease.
    pub generation: i64,
    /// Durable lease expiry (Unix seconds) persisted with the lease
    /// row, so any process can decide succession after a holder
    /// crash. Zero means unknown: leases written before this column
    /// existed, and non-claim journal writers that carry no expiry.
    pub lease_expires_at_unix: i64,
}

/// Builds the fail-closed error for a lost lease acquisition race
/// from the lease that won instead.
pub(crate) fn lease_contended(current: Option<&WriterLease>) -> OpStoreError {
    match current {
        Some(lease) => OpStoreError::LeaseContended {
            holder_subject: Some(lease.writer_id.clone()),
            generation: lease.generation,
            lease_expires_at_unix: lease.lease_expires_at_unix,
        },
        None => OpStoreError::LeaseContended {
            holder_subject: None,
            generation: 0,
            lease_expires_at_unix: 0,
        },
    }
}

/// Validates that an expected lease snapshot names this scope/ref.
pub(crate) fn check_expected_lease(
    expected: &Option<WriterLease>,
    source_key: &str,
    ref_name: &str,
) -> Result<(), OpStoreError> {
    if let Some(expected) = expected {
        if expected.source_key != source_key || expected.ref_name != ref_name {
            return Err(invalid("expectedLease"));
        }
    }
    Ok(())
}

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

/// Recoverable receipt of one operation.
///
/// A receipt is operational evidence: keeping it needs no further Git
/// commit, and reading it never claims a canonical mutation by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    /// Operation identity.
    pub idempotency_key: String,
    /// Canonical source HRN.
    pub source_key: String,
    /// Ref under the operation.
    pub ref_name: String,
    /// SHA-256 of the operation payload.
    pub payload_hash: String,
    /// Journal state at read time.
    pub state: OperationState,
    /// Confirmation profile.
    pub profile: SourceProfile,
    /// Confirmed commit, when confirmed.
    pub confirmed_commit: Option<String>,
    /// Confirmed ref value, when confirmed.
    pub confirmed_ref_value: Option<String>,
    /// Failure reason, when failed or indeterminate.
    pub failure_reason: Option<String>,
    /// Publication state (service-managed profile).
    pub publication_state: String,
}

impl From<&OperationRecord> for Receipt {
    fn from(record: &OperationRecord) -> Self {
        Self {
            idempotency_key: record.idempotency_key.clone(),
            source_key: record.source_key.clone(),
            ref_name: record.ref_name.clone(),
            payload_hash: record.payload_hash.clone(),
            state: record.state,
            profile: record.profile,
            confirmed_commit: record.confirmed_commit.clone(),
            confirmed_ref_value: record.confirmed_ref_value.clone(),
            failure_reason: record.failure_reason.clone(),
            publication_state: record.publication_state.clone(),
        }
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

/// Authority a push presents: the destination it is willing to emit to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushAuthority {
    /// Canonical source HRN the port submits to.
    pub source_key: String,
    /// Ref the port submits to.
    pub ref_name: String,
    /// Confirmation profile the port operates under.
    pub profile: SourceProfile,
}

impl PushAuthority {
    fn render(&self) -> String {
        format!(
            "{} {} {}",
            self.source_key,
            self.ref_name,
            self.profile.as_str()
        )
    }

    fn matches(&self, record: &OperationRecord) -> bool {
        self.source_key == record.source_key
            && self.ref_name == record.ref_name
            && self.profile == record.profile
    }

    fn render_record(record: &OperationRecord) -> String {
        format!(
            "{} {} {}",
            record.source_key,
            record.ref_name,
            record.profile.as_str()
        )
    }
}

/// What one emission attempt observed at the remote side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// The remote applied the payload at this commit and ref value.
    Applied {
        /// Commit the remote points the ref at.
        confirmed_commit: String,
        /// Ref value after the conditional update.
        confirmed_ref_value: String,
    },
    /// The remote conclusively did not apply the payload.
    NotApplied,
    /// The answer was lost or the outcome is otherwise unknown: the
    /// payload may or may not have landed. The operation must be
    /// consulted (observed) before any re-emission.
    Unknown {
        /// Why the outcome is unknown.
        reason: String,
    },
}

/// Remote side of a push: submits one queued operation and reports
/// what is actually there when asked.
///
/// This is the seam where a concrete transport (a conditional Git ref
/// update, a hosted API) plugs in; the journal owns conservation,
/// consultation and receipt persistence around it. Implementations
/// must make `submit` conditional on the queued CAS base and must
/// make `observe` answer from the remote's persisted state, keyed by
/// the operation identity in the queued record.
#[async_trait]
pub trait PushPort: Send + Sync {
    /// The authority this port emits to.
    fn authority(&self) -> PushAuthority;

    /// Emits the queued payload once, conditionally on its recorded
    /// base, and reports the observed outcome.
    async fn submit(&self, queued: &QueuedOperation) -> Result<SubmitOutcome, OpStoreError>;

    /// Reports what the remote actually holds for this operation,
    /// without emitting anything.
    async fn observe(&self, queued: &QueuedOperation) -> Result<ObservedOutcome, OpStoreError>;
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

/// Request to keep an operational receipt with its own authority.
///
/// Operational requests/receipts (for example an execution receipt from
/// a remote runner) are not canonical mutations: storing one needs no
/// Git commit and never confirms a task mutation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationalReceiptInput {
    /// Receipt identity (idempotency key of the operational request).
    pub idempotency_key: String,
    /// Canonical source HRN the receipt belongs to.
    pub source_key: String,
    /// Ref context of the operational request.
    pub ref_name: String,
    /// Receipt kind (for example `remote-execution`).
    pub kind: String,
    /// Payload whose hash binds the receipt identity.
    pub payload: Vec<u8>,
    /// Free-form operational detail kept verbatim.
    pub detail: String,
}

/// Stored operational receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperationalReceipt {
    /// Receipt identity.
    pub idempotency_key: String,
    /// Canonical source HRN.
    pub source_key: String,
    /// Ref context.
    pub ref_name: String,
    /// Receipt kind.
    pub kind: String,
    /// SHA-256 of the payload.
    pub payload_hash: String,
    /// Operational detail.
    pub detail: String,
}

/// One rebuilt projection row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionEntry {
    /// Stable item identity inside the projection.
    pub item_id: String,
    /// Row content rebuilt from the confirmed revision.
    pub content: String,
}

/// Request to rebuild a projection from a confirmed Git revision.
///
/// Rebuilding only ever points at a revision the journal already
/// confirmed; it invents no accepted event and changes no task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebuildProjection {
    /// Canonical source HRN.
    pub source_key: String,
    /// Ref the projection follows.
    pub ref_name: String,
    /// Confirmed commit the entries were read from.
    pub confirmed_commit: String,
    /// Confirmed ref value at that commit.
    pub confirmed_ref_value: String,
    /// Entries read from the confirmed revision.
    pub entries: Vec<ProjectionEntry>,
}

/// Stored projection head and its rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionHead {
    /// Canonical source HRN.
    pub source_key: String,
    /// Ref the projection follows.
    pub ref_name: String,
    /// Confirmed commit the projection points at.
    pub confirmed_commit: String,
    /// Confirmed ref value at that commit.
    pub confirmed_ref_value: String,
    /// Projection rows in insertion order.
    pub entries: Vec<ProjectionEntry>,
}

/// Who an audit event is attributed to.
///
/// The two variants are deliberately not interchangeable: a commit
/// author's *declared* identity is provenance of an external change,
/// never a verified IAM principal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActorProvenance {
    /// Actor verified through the authentication contract.
    Verified {
        /// Canonical actor HRN, preserved verbatim (never truncated).
        actor_hrn: String,
        /// Verified account of the actor.
        account: String,
    },
    /// Provenance of an externally authored change.
    ExternalDeclared {
        /// Author identity as declared by the external change itself.
        declared_author: String,
    },
}

impl ActorProvenance {
    /// Storage kind tag.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Verified { .. } => "verified",
            Self::ExternalDeclared { .. } => "external-declared",
        }
    }

    /// The attributed identity string, verbatim.
    #[must_use]
    pub fn identity(&self) -> &str {
        match self {
            Self::Verified { actor_hrn, .. } => actor_hrn,
            Self::ExternalDeclared { declared_author } => declared_author,
        }
    }

    fn validate(&self) -> Result<(), OpStoreError> {
        match self {
            Self::Verified { actor_hrn, account } => {
                check_actor(actor_hrn, "actorHrn")?;
                // A verified actor HRN must be canonical and is kept
                // whole, including lengths beyond 256 bytes.
                let parsed = Hrn::parse(actor_hrn).map_err(|_| invalid("actorHrn"))?;
                if parsed.canonical() != *actor_hrn {
                    return Err(invalid("actorHrn must be canonical"));
                }
                if account.is_empty() || account.len() > MAX_ACTOR_LEN {
                    return Err(invalid("actorAccount"));
                }
                Ok(())
            }
            Self::ExternalDeclared { declared_author } => {
                check_actor(declared_author, "declaredAuthor")
            }
        }
    }
}

/// One audit event held in the transactional outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditOutboxEvent {
    /// Deduplication identity of the event.
    pub event_id: String,
    /// Operation identity this event belongs to, when applicable.
    pub operation_key: Option<String>,
    /// Use-case action (for example `task.create`).
    pub action: String,
    /// Verified actor or external provenance.
    pub provenance: ActorProvenance,
    /// Canonical source HRN the event concerns, when known.
    pub source_key: Option<String>,
    /// Outcome summary (for example `confirmed`, `failed`).
    pub outcome: String,
    /// Confirmed commit the event points at, when confirmed.
    pub confirmed_commit: Option<String>,
    /// Confirmed ref value, when confirmed.
    pub confirmed_ref_value: Option<String>,
}

impl AuditOutboxEvent {
    pub(crate) fn validate(&self) -> Result<(), OpStoreError> {
        check_key(&self.event_id, "eventId")?;
        if self.action.is_empty() || self.action.len() > 256 {
            return Err(invalid("auditAction"));
        }
        if self.outcome.is_empty() || self.outcome.len() > 256 {
            return Err(invalid("auditOutcome"));
        }
        self.provenance.validate()?;
        if let Some(source) = &self.source_key {
            canonical_source_key(source)?;
        }
        if let Some(commit) = &self.confirmed_commit {
            check_ref_value(commit, "confirmedCommit")?;
        }
        if let Some(reference) = &self.confirmed_ref_value {
            check_ref_value(reference, "confirmedRefValue")?;
        }
        Ok(())
    }
}

/// Stored outbox event plus its delivery state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditOutboxRecord {
    /// The queued event.
    pub event: AuditOutboxEvent,
    /// Whether the owner sink confirmed delivery.
    pub delivered: bool,
    /// Delivery reference recorded at confirmation.
    pub delivery_ref: Option<String>,
}

/// Persistence port for the operation journal and coordination state.
///
/// Implementations must make each method's writes atomic in their own
/// backend (one SQL transaction) and must enforce the state machine and
/// fencing rules identically. Cross-system atomicity with Git is never
/// claimed: `Indeterminate` plus reconciliation is the recovery path.
#[async_trait]
pub trait OperationStore: Send + Sync {
    /// Journals an operation, or replays the existing record when the
    /// identity, payload hash, profile and expected-old value already
    /// match; any difference is rejected with `PayloadMismatch` and no
    /// state change. When `audit` is given, the outbox row is written in
    /// the same transaction as the journal row (the SQL-profile
    /// pattern), including on a replay: a new event is enqueued exactly
    /// as on a first prepare, and an already-stored identical event
    /// stays stored once.
    async fn prepare_and_enqueue_audit(
        &self,
        request: PrepareOperation,
        audit: Option<AuditOutboxEvent>,
    ) -> Result<OperationRecord, OpStoreError>;

    /// Looks up one operation by idempotency key.
    async fn get(&self, idempotency_key: &str) -> Result<Option<OperationRecord>, OpStoreError>;

    /// Returns the recoverable receipt of one operation.
    async fn receipt(&self, idempotency_key: &str) -> Result<Receipt, OpStoreError>;

    /// Confirms a prepared operation at its declared profile point.
    ///
    /// Fails with `StaleGeneration` for a fenced writer, `StaleRef` when
    /// the confirmed head moved past the CAS base, and
    /// `InvalidTransition` unless the operation is `Prepared`.
    /// Re-confirming with identical values replays the same record.
    /// When `audit` is given it is enqueued in the same transaction.
    async fn confirm_and_enqueue_audit(
        &self,
        confirmation: ConfirmOperation,
        audit: Option<AuditOutboxEvent>,
    ) -> Result<OperationRecord, OpStoreError>;

    /// Marks a prepared operation conclusively failed (never applied).
    async fn fail(
        &self,
        idempotency_key: &str,
        writer_id: &str,
        generation: i64,
        reason: &str,
    ) -> Result<OperationRecord, OpStoreError>;

    /// Marks a prepared operation indeterminate after an uncertain crash
    /// window (the effect may or may not have landed).
    async fn mark_indeterminate(
        &self,
        idempotency_key: &str,
        writer_id: &str,
        generation: i64,
        reason: &str,
    ) -> Result<OperationRecord, OpStoreError>;

    /// Resolves a prepared/indeterminate operation from an observed
    /// outcome in the canonical source. `Present` confirms it at the
    /// observed commit/ref; `Absent` fails it. Terminal records replay
    /// only when the observation matches their recorded outcome.
    async fn reconcile(
        &self,
        idempotency_key: &str,
        observed: ObservedOutcome,
    ) -> Result<OperationRecord, OpStoreError>;

    /// Acquires or takes over the writer lease for a source and ref,
    /// conditionally on the caller's expected snapshot (CAS).
    ///
    /// `expected` is the lease the caller observed when it decided
    /// to acquire (`None` when it observed no lease). Inside one
    /// transaction the current row must still match it exactly
    /// (holder, generation and durable expiry); otherwise the call
    /// loses with `LeaseContended` and mints nothing, so two
    /// processes that both read an empty or expired scope cannot
    /// both hold live generations. The current holder re-acquiring
    /// keeps its generation and updates the durable expiry to
    /// `lease_expires_at_unix`. A different writer is refused with
    /// `UnresolvedEffects` while any operation for the source and
    /// ref is prepared or indeterminate; otherwise it receives the
    /// next generation, fencing the previous writer. Whether a
    /// live or expired lease may be succeeded is the caller's
    /// decision, encoded in the snapshot it presents; this method
    /// guarantees that decision was taken against the lease that
    /// is still current at commit time.
    async fn acquire_writer(
        &self,
        source_key: &str,
        ref_name: &str,
        writer_id: &str,
        expected: Option<WriterLease>,
        lease_expires_at_unix: i64,
    ) -> Result<WriterLease, OpStoreError>;

    /// Returns the current writer lease, when one exists.
    async fn current_writer(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<WriterLease>, OpStoreError>;

    /// Lists prepared/indeterminate operations for a source and ref.
    async fn unresolved(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Vec<OperationRecord>, OpStoreError>;

    /// Returns one operation with its conserved payload body (the
    /// local reproducible copy), when the operation exists. Rows
    /// written before payload conservation fail with
    /// [`OpStoreError::MissingPayload`]; a body that no longer hashes
    /// to the recorded identity fails closed as a backend error.
    async fn queued(&self, idempotency_key: &str) -> Result<Option<QueuedOperation>, OpStoreError>;

    /// Lists the local queue for a source and ref: every unresolved
    /// operation in preparation order, payload bodies attached. This
    /// is the copy that survives until each receipt is persisted; an
    /// empty result means nothing local awaits emission.
    async fn pending_queue(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Vec<QueuedOperation>, OpStoreError>;

    /// Returns the last confirmed ref value (CAS head), when confirmed.
    async fn confirmed_head(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<String>, OpStoreError>;

    /// Marks a confirmed service-managed operation as externally published.
    async fn mark_published(&self, idempotency_key: &str) -> Result<OperationRecord, OpStoreError>;

    /// Keeps an operational receipt under its own authority. Replaying
    /// the same identity and payload returns the stored receipt; a
    /// different payload under the same identity is rejected.
    async fn record_operational_receipt(
        &self,
        input: OperationalReceiptInput,
    ) -> Result<OperationalReceipt, OpStoreError>;

    /// Looks up one operational receipt.
    async fn operational_receipt(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<OperationalReceipt>, OpStoreError>;

    /// Rebuilds a projection from a journal-confirmed revision.
    ///
    /// Refused unless the journal holds a confirmed operation for the
    /// source and ref at exactly this commit and ref value.
    async fn rebuild_projection(
        &self,
        rebuild: RebuildProjection,
    ) -> Result<ProjectionHead, OpStoreError>;

    /// Returns the current projection, when one was rebuilt.
    async fn projection(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<ProjectionHead>, OpStoreError>;

    /// Drops a projection (simulates losing derived state).
    async fn clear_projection(&self, source_key: &str, ref_name: &str) -> Result<(), OpStoreError>;

    /// Enqueues one audit event in the outbox (deduplicated by identity).
    async fn enqueue_audit(
        &self,
        event: AuditOutboxEvent,
    ) -> Result<AuditOutboxRecord, OpStoreError>;

    /// Lists pending (queued, not yet sink-confirmed) audit events in
    /// enqueue order.
    async fn pending_audit(&self) -> Result<Vec<AuditOutboxRecord>, OpStoreError>;

    /// Looks up one outbox event by identity.
    async fn audit_event(&self, event_id: &str) -> Result<Option<AuditOutboxRecord>, OpStoreError>;

    /// Confirms delivery of one outbox event by the owner sink.
    async fn mark_audit_delivered(
        &self,
        event_id: &str,
        delivery_ref: &str,
    ) -> Result<AuditOutboxRecord, OpStoreError>;
}

/// Pushes one queued operation to `port` and persists its receipt.
///
/// The operation is consulted by its idempotency key before anything
/// is emitted, and the consultation revalidates, in order: the
/// conserved body against its recorded hash (identity), the queued
/// destination against the port's authority, and the presenting
/// writer/generation against the operation's own. Then:
///
/// - `Confirmed`: the stored receipt is returned and the port is
///   never called, so repeating a push whose first response was lost
///   yields the same receipt with no duplicate change.
/// - `Failed`: the stored receipt is returned; a terminal operation
///   is never re-emitted. A semantic change needs a new operation
///   identity, not a reuse of this key (and reusing the key with a
///   different payload already fails at prepare time).
/// - `Indeterminate`: the port is asked what it actually holds
///   (`observe`) and the operation is reconciled from that answer
///   before any re-emission is even considered; a blind resubmit
///   under the same key never happens.
/// - `Prepared`: the CAS base is revalidated against the confirmed
///   head and the lease against the presenting generation before
///   the single emission. `Applied` persists the receipt through
///   the ordinary conditional confirm; `NotApplied` fails the
///   operation; `Unknown` marks it indeterminate and returns that
///   receipt, leaving consultation as the next step.
///
/// Errors are returned, never swallowed: if the port applied the
/// payload but persisting the receipt fails, the error surfaces and
/// the operation stays consultable by key instead of being silently
/// re-emitted. No cross-system atomicity is claimed; the persisted
/// receipt, not the caller's memory of a response, is the truth.
pub async fn push_queued<S>(
    store: &S,
    port: &dyn PushPort,
    idempotency_key: &str,
    writer_id: &str,
    generation: i64,
) -> Result<Receipt, OpStoreError>
where
    S: OperationStore + ?Sized,
{
    check_key(idempotency_key, "idempotencyKey")?;
    check_actor(writer_id, "writerId")?;
    if generation < 1 {
        return Err(invalid("generation must be >= 1"));
    }
    // Consult first: the local queue copy is authoritative until the
    // receipt is persisted, and a missing key is an error, never an
    // invitation to invent a body.
    let queued = store
        .queued(idempotency_key)
        .await?
        .ok_or_else(|| OpStoreError::NotFound {
            key: idempotency_key.to_string(),
        })?;
    queued.verify_payload_hash()?;
    let record = queued.record.clone();
    let authority = port.authority();
    if !authority.matches(&record) {
        return Err(OpStoreError::AuthorityMismatch {
            key: idempotency_key.to_string(),
            expected: authority.render(),
            actual: PushAuthority::render_record(&record),
        });
    }
    if record.writer_id != writer_id || record.generation != generation {
        let current = store
            .current_writer(&record.source_key, &record.ref_name)
            .await?
            .map_or(record.generation, |lease| lease.generation);
        return Err(OpStoreError::StaleGeneration {
            current,
            presented: generation,
        });
    }
    match record.state {
        OperationState::Confirmed | OperationState::Failed => {
            Ok(store.receipt(idempotency_key).await?)
        }
        OperationState::Indeterminate => {
            let observed = port.observe(&queued).await?;
            let resolved = store.reconcile(idempotency_key, observed).await?;
            Ok(Receipt::from(&resolved))
        }
        OperationState::Prepared => {
            // Revalidate revision and generation before emitting:
            // the explicit base must still be the confirmed head and
            // the presenting writer must still hold the lease.
            let head = store
                .confirmed_head(&record.source_key, &record.ref_name)
                .await?;
            if head != record.expected_old_ref_value {
                return Err(OpStoreError::StaleRef { current: head });
            }
            match store
                .current_writer(&record.source_key, &record.ref_name)
                .await?
            {
                None => {
                    return Err(OpStoreError::NoWriter {
                        source_key: record.source_key.clone(),
                        ref_name: record.ref_name.clone(),
                    });
                }
                Some(lease) if lease.writer_id != writer_id || lease.generation != generation => {
                    return Err(OpStoreError::StaleGeneration {
                        current: lease.generation,
                        presented: generation,
                    });
                }
                Some(_) => {}
            }
            match port.submit(&queued).await? {
                SubmitOutcome::Applied {
                    confirmed_commit,
                    confirmed_ref_value,
                } => {
                    let confirmed = store
                        .confirm_and_enqueue_audit(
                            ConfirmOperation {
                                idempotency_key: idempotency_key.to_string(),
                                writer_id: writer_id.to_string(),
                                generation,
                                confirmed_commit,
                                confirmed_ref_value,
                                expected_old_ref_value: record.expected_old_ref_value.clone(),
                            },
                            None,
                        )
                        .await?;
                    Ok(Receipt::from(&confirmed))
                }
                SubmitOutcome::NotApplied => {
                    let failed = store
                        .fail(
                            idempotency_key,
                            writer_id,
                            generation,
                            "not-applied-on-push",
                        )
                        .await?;
                    Ok(Receipt::from(&failed))
                }
                SubmitOutcome::Unknown { reason } => {
                    let indeterminate = store
                        .mark_indeterminate(idempotency_key, writer_id, generation, &reason)
                        .await?;
                    Ok(Receipt::from(&indeterminate))
                }
            }
        }
    }
}
