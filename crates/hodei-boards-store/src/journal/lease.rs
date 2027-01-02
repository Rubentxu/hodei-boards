//! Writer leases (HDB-189): the fencing lease snapshot and
//! its fail-closed helpers. Extracted verbatim from
//! `journal`; acquisition itself stays with the store
//! implementations behind the facade contract.

use super::identity::invalid;
use super::operation::OpStoreError;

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
    /// Durable release stamp (Unix seconds): when the holder
    /// released this lease generation, persisted with the lease row
    /// so the transition survives the releasing process. Zero means
    /// the generation was never released. Re-acquiring a released
    /// lease is a succession (next generation), never a resumption
    /// of the released generation.
    pub released_at_unix: i64,
}

impl WriterLease {
    /// Whether this generation was durably released by its holder.
    #[must_use]
    pub fn is_released(&self) -> bool {
        self.released_at_unix != 0
    }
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
