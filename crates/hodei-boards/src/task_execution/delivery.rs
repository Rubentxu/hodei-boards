//! Delivery (HDB-186): receipt ingest, at-least-once delivery
//! to the reference consumer, lost-response reconciliation and
//! the delivery projection. Extracted verbatim from the
//! `task_execution` facade; issuance lives in
//! [`super::dispatch`], the local-profile composition in
//! [`super::local_profile`] and the deterministic demonstration
//! in [`super::demo`].

use hodei_boards_core::{
    derive_delivery_state, evaluate_receipt, latest_result_receipt, CurrentBinding,
    ExecutionError as ContractError, ExecutionReceipt, ExecutionRequest, ReceiptRejectionCode,
    ReceiptVerdict, ReferenceExecutor,
};
use hodei_boards_store::{payload_hash, OperationalReceiptInput};

use super::{
    attempt_key, exec_ref, outbox_event_id, receipt_key, DeliveryProjection, DeliveryReport,
    ExecutionService, ExecutionServiceError, ProjectedReceipt, ReceiptIngestOutcome,
    ReconcileReport, DELIVERY_ATTEMPT_KIND, RECEIPT_PROBE_LIMIT, RECEIPT_RECEIPT_KIND,
};

impl ExecutionService {
    async fn ingest_locked(
        &self,
        request: &ExecutionRequest,
        receipt: &ExecutionReceipt,
        current: &CurrentBinding,
        delegator_may: bool,
        now_unix: i64,
    ) -> Result<ReceiptIngestOutcome, ExecutionServiceError> {
        let verdict = evaluate_receipt(request, receipt, current, delegator_may, now_unix)
            .map_err(|code| ExecutionServiceError::ReceiptRejected { code })?;
        if receipt.sequence > RECEIPT_PROBE_LIMIT {
            return Err(ExecutionServiceError::Contract(
                ContractError::InvalidField("sequence"),
            ));
        }
        let key = receipt_key(&request.request_id, receipt.sequence);
        let payload = receipt.canonical_json();
        if let Some(existing) = self.store.operational_receipt(&key).await? {
            let same = existing.kind == RECEIPT_RECEIPT_KIND
                && existing.source_key == self.source_key
                && existing.payload_hash == payload_hash(&payload)
                && existing.detail.as_bytes() == payload.as_slice();
            if same {
                return Ok(ReceiptIngestOutcome {
                    sequence: receipt.sequence,
                    receipt_id: receipt.receipt_id.clone(),
                    verdict: "duplicate",
                });
            }
            return Err(ExecutionServiceError::PayloadMismatch {
                request_id: receipt.receipt_id.clone(),
            });
        }
        self.store
            .record_operational_receipt(OperationalReceiptInput {
                idempotency_key: key,
                source_key: self.source_key.clone(),
                ref_name: exec_ref(&request.request_id),
                kind: RECEIPT_RECEIPT_KIND.to_string(),
                payload: payload.clone(),
                detail: String::from_utf8(payload).unwrap_or_default(),
            })
            .await?;
        Ok(ReceiptIngestOutcome {
            sequence: receipt.sequence,
            receipt_id: receipt.receipt_id.clone(),
            verdict: match verdict {
                ReceiptVerdict::Current => "current",
                ReceiptVerdict::Historical => "historical",
            },
        })
    }

    /// Ingests one externally presented receipt (authenticated by
    /// binding: only the effective actor's faithful echo is
    /// accepted; rejections are value-free). Faithful-but-stale
    /// receipts are stored as history. Duplicates replay.
    pub async fn ingest_receipt(
        &self,
        request_id: &str,
        receipt: &ExecutionReceipt,
        current: &CurrentBinding,
        delegator_may: bool,
        now_unix: i64,
    ) -> Result<ReceiptIngestOutcome, ExecutionServiceError> {
        let _guard = self.lock.lock().await;
        let Some(request) = self.read_request_locked(request_id).await? else {
            return Err(ExecutionServiceError::NotFound);
        };
        if receipt.request_id != request_id {
            return Err(ExecutionServiceError::ReceiptRejected {
                code: ReceiptRejectionCode::BindingMismatch,
            });
        }
        self.ingest_locked(&request, receipt, current, delegator_may, now_unix)
            .await
    }

    async fn mark_delivered(
        &self,
        request_id: &str,
        delivery_ref: &str,
    ) -> Result<(), ExecutionServiceError> {
        let reference = if delivery_ref.is_empty() {
            request_id
        } else {
            delivery_ref
        };
        self.store
            .mark_audit_delivered(&outbox_event_id(request_id), reference)
            .await?;
        Ok(())
    }

    /// Delivers one request to the reference consumer (at least
    /// once), journals the attempt before calling it, ingests the
    /// minted receipts idempotently and only then confirms the
    /// outbox row delivered. With `lose_response`, the consumer is
    /// called but its response is discarded: the attempt stays
    /// journaled, no receipt is ingested, and the projection reads
    /// `unknown-result` until [`Self::reconcile`].
    ///
    /// Two replay guards run before any new emission, so a retry
    /// never burns budget or collides with stored receipts:
    ///
    /// - stored receipts with a consumer that holds nothing (a
    ///   fresh process) replay the stored receipts as duplicates,
    ///   with no new attempt journaled and no consumer call;
    /// - a pending attempt without receipts (`unknown-result`)
    ///   reconciles through the consumer lookup first and only
    ///   re-emits when that lookup confirms the consumer holds
    ///   nothing for the request. A second effect is never
    ///   emitted blindly.
    #[allow(clippy::too_many_arguments)]
    pub async fn deliver(
        &self,
        request_id: &str,
        harness: &mut ReferenceExecutor,
        current: &CurrentBinding,
        delegator_may: bool,
        now_unix: i64,
        lose_response: bool,
    ) -> Result<DeliveryReport, ExecutionServiceError> {
        let _guard = self.lock.lock().await;
        let Some(request) = self.read_request_locked(request_id).await? else {
            return Err(ExecutionServiceError::NotFound);
        };
        if now_unix > request.limits.deadline_unix {
            return Err(ExecutionServiceError::DeadlineExceeded);
        }
        let attempts = self.count_attempts(request_id).await?;
        let stored = self.collect_receipts(request_id).await?;
        let looked_up: Option<Vec<ExecutionReceipt>> =
            harness.lookup(request_id).map(<[ExecutionReceipt]>::to_vec);
        if !stored.is_empty() && looked_up.is_none() {
            // Cross-process replay: this consumer never saw the
            // request, so calling it would mint divergent receipts
            // (a new delivery attempt number) colliding with the
            // stored ones. The stored receipts are the durable
            // truth; report them as duplicates without journaling
            // an attempt or calling the consumer.
            let verdicts = stored
                .iter()
                .map(|receipt| ReceiptIngestOutcome {
                    sequence: receipt.sequence,
                    receipt_id: receipt.receipt_id.clone(),
                    verdict: "duplicate",
                })
                .collect();
            return Ok(DeliveryReport {
                request_id: request_id.to_string(),
                attempt: attempts,
                response_lost: false,
                verdicts,
            });
        }
        if attempts > 0 && stored.is_empty() {
            if let Some(minted) = &looked_up {
                // Unknown-result: reconcile through the lookup
                // before any re-emission. No new attempt is
                // journaled and the consumer is not called again.
                let mut verdicts = Vec::new();
                for receipt in minted {
                    verdicts.push(
                        self.ingest_locked(&request, receipt, current, delegator_may, now_unix)
                            .await?,
                    );
                }
                let delivery_ref = minted
                    .last()
                    .map(|receipt| receipt.receipt_id.clone())
                    .unwrap_or_else(|| request_id.to_string());
                self.mark_delivered(request_id, &delivery_ref).await?;
                return Ok(DeliveryReport {
                    request_id: request_id.to_string(),
                    attempt: attempts,
                    response_lost: false,
                    verdicts,
                });
            }
            // The lookup confirms this consumer holds nothing for
            // the request; only now may delivery re-emit below.
        }
        if attempts >= request.limits.max_deliveries {
            return Err(ExecutionServiceError::DeliveriesExhausted);
        }
        let attempt = attempts + 1;
        let attempt_payload = serde_json::json!({
            "requestId": request_id,
            "attempt": attempt,
            "at": now_unix,
        })
        .to_string();
        self.store
            .record_operational_receipt(OperationalReceiptInput {
                idempotency_key: attempt_key(request_id, attempt),
                source_key: self.source_key.clone(),
                ref_name: exec_ref(request_id),
                kind: DELIVERY_ATTEMPT_KIND.to_string(),
                payload: attempt_payload.clone().into_bytes(),
                detail: attempt_payload,
            })
            .await?;
        let minted = harness.consume(&request, delegator_may, attempt, now_unix);
        if lose_response {
            return Ok(DeliveryReport {
                request_id: request_id.to_string(),
                attempt,
                response_lost: true,
                verdicts: Vec::new(),
            });
        }
        let mut verdicts = Vec::new();
        for receipt in &minted {
            verdicts.push(
                self.ingest_locked(&request, receipt, current, delegator_may, now_unix)
                    .await?,
            );
        }
        let delivery_ref = minted
            .last()
            .map(|receipt| receipt.receipt_id.clone())
            .unwrap_or_else(|| request_id.to_string());
        self.mark_delivered(request_id, &delivery_ref).await?;
        Ok(DeliveryReport {
            request_id: request_id.to_string(),
            attempt,
            response_lost: false,
            verdicts,
        })
    }

    /// Reconciles a lost response *before* any re-emission: when
    /// receipts are already stored nothing happens; otherwise the
    /// consumer is asked through its lookup (no new delivery, no
    /// new effect) and whatever it minted is ingested. When the
    /// consumer holds nothing, `reconciled` stays `false` and the
    /// caller must not re-emit blindly.
    pub async fn reconcile(
        &self,
        request_id: &str,
        harness: &ReferenceExecutor,
        current: &CurrentBinding,
        delegator_may: bool,
        now_unix: i64,
    ) -> Result<ReconcileReport, ExecutionServiceError> {
        let _guard = self.lock.lock().await;
        let Some(request) = self.read_request_locked(request_id).await? else {
            return Err(ExecutionServiceError::NotFound);
        };
        if !self.collect_receipts(request_id).await?.is_empty() {
            return Ok(ReconcileReport {
                request_id: request_id.to_string(),
                reconciled: true,
                verdicts: Vec::new(),
            });
        }
        let Some(minted) = harness.lookup(request_id) else {
            return Ok(ReconcileReport {
                request_id: request_id.to_string(),
                reconciled: false,
                verdicts: Vec::new(),
            });
        };
        let minted: Vec<ExecutionReceipt> = minted.to_vec();
        let mut verdicts = Vec::new();
        for receipt in &minted {
            verdicts.push(
                self.ingest_locked(&request, receipt, current, delegator_may, now_unix)
                    .await?,
            );
        }
        let delivery_ref = minted
            .last()
            .map(|receipt| receipt.receipt_id.clone())
            .unwrap_or_else(|| request_id.to_string());
        self.mark_delivered(request_id, &delivery_ref).await?;
        Ok(ReconcileReport {
            request_id: request_id.to_string(),
            reconciled: true,
            verdicts,
        })
    }

    /// Builds the delivery projection for one request against the
    /// binding observed now. Historical receipts stay listed as
    /// history; only a still-current result associates.
    pub async fn projection(
        &self,
        request_id: &str,
        current: &CurrentBinding,
        delegator_may: bool,
        now_unix: i64,
    ) -> Result<DeliveryProjection, ExecutionServiceError> {
        let _guard = self.lock.lock().await;
        let Some(request) = self.read_request_locked(request_id).await? else {
            return Err(ExecutionServiceError::NotFound);
        };
        let stored = self.collect_receipts(request_id).await?;
        let attempts = self.count_attempts(request_id).await?;
        let mut projected = Vec::new();
        let mut current_receipts: Vec<ExecutionReceipt> = Vec::new();
        for receipt in &stored {
            let (verdict, is_current) =
                match evaluate_receipt(&request, receipt, current, delegator_may, now_unix) {
                    Ok(ReceiptVerdict::Current) => ("current", true),
                    Ok(ReceiptVerdict::Historical) => ("historical", false),
                    Err(_) => ("unverifiable", false),
                };
            if is_current {
                current_receipts.push(receipt.clone());
            }
            projected.push(ProjectedReceipt {
                receipt: receipt.clone(),
                verdict,
            });
        }
        // Delivery state describes what was observed, historical
        // or not; only association (current_result and the linked
        // references) is restricted to still-current receipts.
        let delivery_state = derive_delivery_state(&stored);
        let unknown_result = attempts > 0 && stored.is_empty();
        let current_result = latest_result_receipt(&current_receipts).cloned();
        let work_order_ref = current_receipts
            .iter()
            .filter_map(|receipt| receipt.work_order_ref.clone())
            .last();
        let run_ref = current_result
            .as_ref()
            .and_then(|receipt| receipt.run_ref.clone())
            .or_else(|| {
                current_receipts
                    .iter()
                    .filter_map(|receipt| receipt.run_ref.clone())
                    .last()
            });
        Ok(DeliveryProjection {
            request_id: request_id.to_string(),
            state: delivery_state.wire_name(unknown_result).to_string(),
            delivery_state,
            unknown_result,
            delivery_attempts: attempts,
            receipts: projected,
            current_result,
            work_order_ref,
            run_ref,
        })
    }
}
