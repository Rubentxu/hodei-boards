//! Budget measurement and fitting for context capsules (HDB-154).
//!
//! The budget is expressed in the declared unit/counter (UTF-8
//! bytes of the canonical compact JSON body). This module owns
//! that measurement and the inclusive fit rule: a candidate body
//! fits when its measured size is less than or equal to the
//! limit, and the mandatory minimum is the measured size of the
//! mandatory body. It never builds the authorized projection:
//! callers assemble candidate data and resources in their fixed
//! order and ask here whether each candidate fits whole.

use serde::{Deserialize, Serialize};

use super::checkpoint::{ContextDelta, ContextResync};
use super::{
    ContextAuthority, ContextIdentity, ContextManifest, ContextResources, ContextTaskData,
    CONTEXT_SCHEMA_VERSION,
};

/// Declared budget unit: UTF-8 bytes.
pub const BUDGET_UNIT: &str = "bytes";

/// Declared budget counter: canonical compact JSON of the capsule body.
pub const BUDGET_COUNTER: &str = "canonical-json-bytes";

/// Default explicit budget for a capsule request, in BUDGET_UNIT.
pub const DEFAULT_BUDGET_BYTES: u32 = 16_384;

/// Conservative bytes-per-token heuristic used for approximate token
/// estimates when comparing a delta against a full capsule.
pub const APPROX_BYTES_PER_TOKEN: u32 = 4;

/// Estimates token count from UTF-8 byte length using ceiling division
/// by [`APPROX_BYTES_PER_TOKEN`].
#[must_use]
pub const fn approx_tokens_for_bytes(bytes: u32) -> u32 {
    bytes.div_ceil(APPROX_BYTES_PER_TOKEN)
}

/// Measured bytes and approximate tokens comparing an incremental
/// delta payload against the full capsule body (HDB-259 / UXLAB-S12).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSizeComparison {
    /// Canonical JSON byte length of the full capsule body (without delta).
    pub full_capsule_bytes: u32,
    /// Approximate token count for `full_capsule_bytes`.
    pub full_capsule_approx_tokens: u32,
    /// Canonical JSON byte length of the delta payload, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_bytes: Option<u32>,
    /// Approximate token count for `delta_bytes`, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_approx_tokens: Option<u32>,
    /// Bytes saved by delivering the delta instead of the full capsule.
    pub saved_bytes: u32,
    /// Approximate tokens saved by delivering the delta.
    pub saved_approx_tokens: u32,
}

/// One declared budget omission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextOmission {
    /// Omitted optional field name.
    pub field: String,
    /// Stable omission reason (budget).
    pub reason: String,
}

/// Budget usage report in the declared unit/counter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextBudgetReport {
    /// Declared unit.
    pub unit: String,
    /// Declared counter.
    pub counter: String,
    /// Requested limit, in the declared unit.
    pub limit: u32,
    /// Measured size of the accepted capsule body.
    pub used: u32,
    /// Approximate token count for `used` bytes (ceiling of UTF-8 bytes / 4).
    #[serde(default)]
    pub approx_tokens: u32,
    /// Smallest budget that accepts the mandatory block.
    pub mandatory_minimum: u32,
}

/// Serializable capsule body measured by the budget.
///
/// Omission declarations are metadata describing the delivery and are
/// not counted against the content budget; adding an optional block
/// therefore never reduces the measured size.
#[derive(Serialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub(super) struct CapsuleBody<'a> {
    pub(super) schema_version: &'a str,
    pub(super) identity: &'a ContextIdentity,
    pub(super) manifest: &'a ContextManifest,
    pub(super) authority: &'a ContextAuthority,
    pub(super) data: &'a ContextTaskData,
    pub(super) resources: &'a ContextResources,
    pub(super) delta: Option<&'a ContextDelta>,
    pub(super) resync: Option<&'a ContextResync>,
}

/// Full digested body, including the omission declarations.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DigestBody<'a> {
    #[serde(flatten)]
    pub(super) body: CapsuleBody<'a>,
    pub(super) omissions: &'a [ContextOmission],
}

pub(super) fn measure_body(body: &CapsuleBody<'_>) -> Vec<u8> {
    serde_json::to_vec(body).unwrap_or_default()
}

pub(super) fn omissions_for(fields: &[&str]) -> Vec<ContextOmission> {
    fields
        .iter()
        .map(|field| ContextOmission {
            field: (*field).to_string(),
            reason: "budget".to_string(),
        })
        .collect()
}

/// One included optional candidate: measured size, data,
/// resources, delta and remaining omissions.
type IncludedCandidate = (
    u32,
    ContextTaskData,
    ContextResources,
    Option<ContextDelta>,
    Vec<&'static str>,
);

/// Includes one optional candidate whole when the measured body
/// fits the limit (inclusive), exactly as the former closure in
/// `build_capsule` did. The caller keeps the fixed optional
/// order and the authorized projection construction.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_include(
    identity: &ContextIdentity,
    manifest: &ContextManifest,
    authority: &ContextAuthority,
    resync: Option<&ContextResync>,
    limit: u32,
    candidate_data: ContextTaskData,
    candidate_delta: Option<ContextDelta>,
    candidate_resources: ContextResources,
    candidate_omissions: Vec<&'static str>,
) -> Option<IncludedCandidate> {
    let body = CapsuleBody {
        schema_version: CONTEXT_SCHEMA_VERSION,
        identity,
        manifest,
        authority,
        data: &candidate_data,
        resources: &candidate_resources,
        delta: candidate_delta.as_ref(),
        resync,
    };
    let size = measure_body(&body).len() as u32;
    if size <= limit {
        Some((
            size,
            candidate_data,
            candidate_resources,
            candidate_delta,
            candidate_omissions,
        ))
    } else {
        None
    }
}
