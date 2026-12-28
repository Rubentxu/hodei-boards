//! Operation identity (HDB-189): payload hash, input bounds,
//! field validation and canonical source keys. Extracted
//! verbatim from `journal`; the facade keeps the store
//! contract and the push coordination.

use hodei_hrn::Hrn;
use sha2::{Digest, Sha256};

use super::operation::OpStoreError;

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

pub(super) fn invalid(field: &'static str) -> OpStoreError {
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
