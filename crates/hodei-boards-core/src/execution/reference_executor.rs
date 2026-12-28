//! Deterministic in-process reference executor: consumes the
//! typed request contract and answers with bound receipts,
//! deduplicated by request identity.

use std::collections::BTreeMap;

use crate::evidence::{criterion_identity, sha256_hex, ExecutionResult};

use super::receipt::{ExecutionReceipt, ReceiptKind, RunRef, EXECUTION_RECEIPT_SCHEMA_VERSION};
use super::request::{ExecutionRequest, ExecutionRoute};

/// Runtime label of the deterministic reference executor.
pub const REFERENCE_RUNTIME: &str = "reference-harness";

/// One consumed request inside the reference executor: the receipts
/// minted on first consumption and the execution-effect count.
/// Effects are exactly-once *inside this consumer* (deduplicated by
/// request identity); deliveries are at-least-once and counted
/// separately. Neither claims exactly-once execution anywhere else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsumedRequest {
    /// Receipts minted on first consumption, in sequence order.
    pub receipts: Vec<ExecutionReceipt>,
    /// Execution effects produced: 0 or 1 for this consumer.
    pub effects: u64,
}

/// Deterministic reference executor (AC2/AC5): consumes the typed
/// contract in-process with no LLM, no Factory and no scheduler,
/// deduplicates by request identity, and answers with receipts
/// bound to the request's task, revision and criterion. It holds
/// no task and can never move one to `Done`; association is the
/// caller's projection over the receipts.
#[derive(Debug, Clone, Default)]
pub struct ReferenceExecutor {
    consumed: BTreeMap<String, ConsumedRequest>,
    deliveries: BTreeMap<String, u32>,
}

impl ReferenceExecutor {
    /// Builds an empty executor.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of delivery attempts this consumer has seen for one
    /// request identity (duplicates included).
    #[must_use]
    pub fn delivery_count(&self, request_id: &str) -> u32 {
        self.deliveries.get(request_id).copied().unwrap_or(0)
    }

    /// Execution effects this consumer produced for one request
    /// identity: at most 1, however many deliveries arrived.
    #[must_use]
    pub fn effect_count(&self, request_id: &str) -> u64 {
        self.consumed
            .get(request_id)
            .map_or(0, |record| record.effects)
    }

    /// Reconciliation query for a lost response: returns the
    /// originally minted receipts without consuming again, without
    /// counting a delivery and without any new effect. Callers
    /// must reconcile through this before re-emitting (AC4).
    #[must_use]
    pub fn lookup(&self, request_id: &str) -> Option<&[ExecutionReceipt]> {
        self.consumed
            .get(request_id)
            .map(|record| record.receipts.as_slice())
    }

    /// Consumes one delivery of a request and returns its receipts
    /// in sequence order. A repeated delivery of the same request
    /// identity returns the originally minted receipts verbatim
    /// (same IDs, same run, same bytes) and produces no new effect.
    ///
    /// Deterministic rules, in order:
    /// - a request whose route is not `reference-harness` is
    ///   rejected (`route-not-served-by-reference-harness`): this
    ///   consumer is not Factory and never impersonates it;
    /// - a request failing validation (including delegation
    ///   verification with the caller's `delegator_may`) is
    ///   rejected (`invalid-request`) with zero effects;
    /// - otherwise the consumer admits and executes exactly once,
    ///   reporting `pass` when the criterion binding is
    ///   self-consistent.
    pub fn consume(
        &mut self,
        request: &ExecutionRequest,
        delegator_may: bool,
        delivery_attempt: u32,
        now_unix: i64,
    ) -> Vec<ExecutionReceipt> {
        *self
            .deliveries
            .entry(request.request_id.clone())
            .or_insert(0) += 1;
        if let Some(record) = self.consumed.get(&request.request_id) {
            return record.receipts.clone();
        }
        let receipt_id = |sequence: u64| format!("{}:receipt:{sequence}", request.request_id);
        let base = |kind: ReceiptKind, sequence: u64| ExecutionReceipt {
            schema_version: EXECUTION_RECEIPT_SCHEMA_VERSION.to_string(),
            receipt_id: receipt_id(sequence),
            request_id: request.request_id.clone(),
            sequence,
            kind,
            identity: request.identity.clone(),
            task_revision: request.task_revision.clone(),
            criterion_hash: request.criterion.criterion_hash.clone(),
            requester: request.requester.clone(),
            issuer: request.effective_actor.clone(),
            delegation: request.delegation.clone(),
            work_order_ref: request.work_order_ref.clone(),
            run_ref: None,
            result: None,
            reason: None,
            delivery_attempt,
            issued_at_unix: now_unix,
        };
        let rejected = |reason: &str| ExecutionReceipt {
            reason: Some(reason.to_string()),
            ..base(ReceiptKind::Rejected, 1)
        };
        let (receipts, effects) = if request.route != ExecutionRoute::ReferenceHarness {
            (vec![rejected("route-not-served-by-reference-harness")], 0)
        } else if request.validate(delegator_may, now_unix).is_err() {
            (vec![rejected("invalid-request")], 0)
        } else {
            let run_ref = RunRef {
                run_id: format!(
                    "run:reference:{}",
                    &sha256_hex(request.request_id.as_bytes())[..24]
                ),
                runtime: REFERENCE_RUNTIME.to_string(),
            };
            let outcome = if criterion_identity(&request.criterion.criterion_text)
                == request.criterion.criterion_hash
            {
                ExecutionResult::Pass
            } else {
                ExecutionResult::Fail
            };
            (
                vec![
                    ExecutionReceipt {
                        run_ref: Some(run_ref.clone()),
                        ..base(ReceiptKind::Admitted, 1)
                    },
                    ExecutionReceipt {
                        run_ref: Some(run_ref),
                        result: Some(outcome),
                        ..base(ReceiptKind::Result, 2)
                    },
                ],
                1,
            )
        };
        self.consumed.insert(
            request.request_id.clone(),
            ConsumedRequest {
                receipts: receipts.clone(),
                effects,
            },
        );
        receipts
    }
}
