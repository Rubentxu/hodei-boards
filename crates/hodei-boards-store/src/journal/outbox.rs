//! Pending dispatch and audit outbox (HDB-189): push
//! authority, submit outcomes and the remote port trait,
//! plus audit provenance and outbox events. Extracted
//! verbatim from `journal`; `push_queued` in the facade
//! still orders consultation, dispatch and durable
//! persistence around this port.

use async_trait::async_trait;
use hodei_hrn::Hrn;

use super::identity::{
    canonical_source_key, check_actor, check_key, check_ref_value, invalid, MAX_ACTOR_LEN,
};
use super::operation::{
    ObservedOutcome, OpStoreError, OperationRecord, QueuedOperation, SourceProfile,
};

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
    pub(super) fn render(&self) -> String {
        format!(
            "{} {} {}",
            self.source_key,
            self.ref_name,
            self.profile.as_str()
        )
    }

    pub(super) fn matches(&self, record: &OperationRecord) -> bool {
        self.source_key == record.source_key
            && self.ref_name == record.ref_name
            && self.profile == record.profile
    }

    pub(super) fn render_record(record: &OperationRecord) -> String {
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
