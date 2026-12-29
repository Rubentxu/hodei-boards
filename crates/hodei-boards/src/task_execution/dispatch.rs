//! Outbox issuance (HDB-186): preparing and confirming one
//! journal operation per request, idempotent replay, request
//! reads and the pending-delivery listing. Extracted verbatim
//! from the `task_execution` facade; delivery, reconciliation
//! and projection live in [`super::delivery`], the local-profile
//! composition in [`super::local_profile`] and the deterministic
//! demonstration in [`super::demo`].

use hodei_boards_core::{ExecutionRequest, VerifiedPrincipal};
use hodei_boards_store::{
    ActorProvenance, AuditOutboxEvent, ConfirmOperation, OperationalReceiptInput, PrepareOperation,
    SourceProfile, PENDING_AUDIT_PAGE_SIZE,
};
use hodei_hrn::Hrn;

use super::{
    exec_ref, op_key, outbox_event_id, ExecutionService, ExecutionServiceError, IssuedRequest,
    EXECUTION_OUTBOX_ACTION, REQUEST_RECEIPT_KIND,
};

fn provenance_for(principal: &VerifiedPrincipal) -> ActorProvenance {
    let is_canonical_hrn = principal
        .subject
        .parse::<Hrn>()
        .map(|hrn| hrn.canonical() == principal.subject)
        .unwrap_or(false);
    match (&principal.account, is_canonical_hrn) {
        (Some(account), true) => ActorProvenance::Verified {
            actor_hrn: principal.subject.clone(),
            account: account.clone(),
        },
        _ => ActorProvenance::ExternalDeclared {
            declared_author: principal.subject.clone(),
        },
    }
}

fn outbox_event(request: &ExecutionRequest, source_key: &str) -> AuditOutboxEvent {
    AuditOutboxEvent {
        event_id: outbox_event_id(&request.request_id),
        operation_key: Some(op_key(&request.request_id)),
        action: EXECUTION_OUTBOX_ACTION.to_string(),
        provenance: provenance_for(&request.effective_actor),
        source_key: Some(source_key.to_string()),
        outcome: "confirmed".to_string(),
        confirmed_commit: Some(request.task_revision.clone()),
        confirmed_ref_value: Some(request.task_revision.clone()),
    }
}

impl ExecutionService {
    /// Issues (or idempotently replays) one request at the durable
    /// outbox. The journal operation is prepared and confirmed in
    /// the HST-02 journal and the delivery row enqueued in its
    /// audit outbox before the request payload receipt is kept, so
    /// a confirmed operational request always precedes delivery.
    pub async fn issue(
        &self,
        request: &ExecutionRequest,
        delegator_may: bool,
        now_unix: i64,
    ) -> Result<IssuedRequest, ExecutionServiceError> {
        request.validate(delegator_may, now_unix)?;
        let _guard = self.lock.lock().await;
        let key = op_key(&request.request_id);
        if let Some(existing) = self.store.operational_receipt(&key).await? {
            let same = existing.kind == REQUEST_RECEIPT_KIND
                && existing.source_key == self.source_key
                && existing.detail.as_bytes() == request.canonical_json().as_slice();
            if !same {
                return Err(ExecutionServiceError::PayloadMismatch {
                    request_id: request.request_id.clone(),
                });
            }
            let stored = self
                .read_request_locked(&request.request_id)
                .await?
                .expect("receipt just observed");
            let generation = self
                .store
                .get(&key)
                .await?
                .map_or(0, |record| record.generation);
            return Ok(IssuedRequest {
                request: stored,
                replayed: true,
                generation,
            });
        }
        let writer_id = request.effective_actor.subject.clone();
        let ref_name = exec_ref(&request.request_id);
        // Non-claim journal writers carry no lease expiry (0); the
        // expected snapshot keeps acquisition conditional so a
        // concurrent process minting this ref first wins fail-closed.
        let expected = self
            .store
            .current_writer(&self.source_key, &ref_name)
            .await?;
        let lease = self
            .store
            .acquire_writer(&self.source_key, &ref_name, &writer_id, expected, 0)
            .await?;
        let payload = request.canonical_json();
        self.store
            .prepare_and_enqueue_audit(
                PrepareOperation {
                    idempotency_key: key.clone(),
                    source_key: self.source_key.clone(),
                    ref_name: ref_name.clone(),
                    payload: payload.clone(),
                    profile: SourceProfile::ServiceManaged,
                    expected_old_ref_value: None,
                    writer_id: writer_id.clone(),
                    generation: lease.generation,
                },
                None,
            )
            .await?;
        self.store
            .confirm_and_enqueue_audit(
                ConfirmOperation {
                    idempotency_key: key.clone(),
                    writer_id: writer_id.clone(),
                    generation: lease.generation,
                    confirmed_commit: request.task_revision.clone(),
                    confirmed_ref_value: request.task_revision.clone(),
                    expected_old_ref_value: None,
                },
                Some(outbox_event(request, &self.source_key)),
            )
            .await?;
        self.store
            .record_operational_receipt(OperationalReceiptInput {
                idempotency_key: key,
                source_key: self.source_key.clone(),
                ref_name,
                kind: REQUEST_RECEIPT_KIND.to_string(),
                payload: payload.clone(),
                detail: String::from_utf8(payload).unwrap_or_default(),
            })
            .await?;
        Ok(IssuedRequest {
            request: request.clone(),
            replayed: false,
            generation: lease.generation,
        })
    }

    /// Reads back one issued request by identity.
    pub async fn read_request(
        &self,
        request_id: &str,
    ) -> Result<Option<ExecutionRequest>, ExecutionServiceError> {
        let _guard = self.lock.lock().await;
        self.read_request_locked(request_id).await
    }

    /// Request identities whose delivery row is still pending in
    /// the journal outbox, in enqueue order.
    ///
    /// Paginated (HDB-307): pages through the pending set with
    /// `LIMIT`/`OFFSET` instead of materializing it whole. This
    /// is best-effort under concurrent drains (HDB-307 F4): a
    /// drain between pages shifts the OFFSET windows and may
    /// skip (or repeat) rows, so callers needing the exact
    /// pending set must reconcile with a later read.
    pub async fn pending_requests(&self) -> Result<Vec<String>, ExecutionServiceError> {
        let mut requests = Vec::new();
        let mut offset = 0;
        loop {
            let page = self
                .store
                .pending_audit_page(PENDING_AUDIT_PAGE_SIZE, offset)
                .await?;
            let page_len = page.len();
            requests.extend(
                page.into_iter()
                    .filter(|record| record.event.action == EXECUTION_OUTBOX_ACTION)
                    .filter_map(|record| {
                        record
                            .event
                            .event_id
                            .strip_prefix("exec-outbox:")
                            .map(str::to_string)
                    }),
            );
            if page_len < PENDING_AUDIT_PAGE_SIZE {
                break;
            }
            offset += page_len;
        }
        Ok(requests)
    }
}
