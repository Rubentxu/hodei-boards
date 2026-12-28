//! Receipts and projections (HDB-189): recoverable
//! operation receipts, operational receipts under their
//! own authority and rebuilt projection heads. Extracted
//! verbatim from `journal`.

use super::operation::{OperationRecord, OperationState, SourceProfile};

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
