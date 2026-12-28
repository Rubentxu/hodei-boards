//! HDB-35 (INT-01) integration: durable execution outbox over the
//! HST-02 journal, deterministic reference consumer, idempotent
//! receipts, lost-response reconciliation, oracle-free cross-scope
//! rejection, and the CLI demo never touching the task file.
//!
//! The cases are split by responsibility under
//! `execution_receipts/`: replay (idempotent issue, duplicate
//! delivery and lost-response reconciliation by lookup),
//! authority (oracle-free cross-scope rejection, moved
//! revisions, factory linkage, delegation and limits failing
//! closed) and cli (the demo never touching the task file and
//! replay/reconcile with read-only state across processes).
//! The shared fixtures stay in this root module.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::task_execution::{
    ExecutionService, ExecutionServiceError, EXECUTION_OUTBOX_ACTION, RECEIPT_PROBE_LIMIT,
};
use hodei_boards_core::extension::TaskIdentity;
use hodei_boards_core::{
    context_hrn, criterion_identity, CriterionBinding, CurrentBinding, DelegationGrant,
    ExecutionLimits, ExecutionReceipt, ExecutionRequest, ExecutionRoute, ReceiptKind,
    ReceiptRejectionCode, ReferenceExecutor, RunRef, VerifiedPrincipal, WorkOrderRef,
    EXECUTION_ACTION, EXECUTION_RECEIPT_SCHEMA_VERSION, EXECUTION_SCHEMA_VERSION,
    MAX_RECEIPT_SEQUENCE, PRINCIPAL_SERVICE_ACCOUNT, PRINCIPAL_USER, PROVIDER_HOSTED_SQL,
};
use hodei_boards_store::{OperationStore, SqliteOperationStore};

const NOW: i64 = 1_900_000_000;
const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn requester() -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: "hrn:hodei:iam:global:acme:User/alice".to_string(),
        kind: PRINCIPAL_USER.to_string(),
        account: Some("acme".to_string()),
    }
}

fn effective() -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: "hrn:hodei:iam:global:acme:ServiceAccount/runner".to_string(),
        kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
        account: Some("acme".to_string()),
    }
}

fn delegation() -> DelegationGrant {
    DelegationGrant {
        grant_id: "grant-1".to_string(),
        executor_subject: effective().subject.clone(),
        executor_kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
        executor_account: Some("acme".to_string()),
        delegator_subject: requester().subject.clone(),
        delegator_kind: PRINCIPAL_USER.to_string(),
        delegator_account: Some("acme".to_string()),
        account: "acme".to_string(),
        actions: vec![EXECUTION_ACTION.to_string()],
        resources: vec!["HDB-1".to_string()],
        expires_at_unix: NOW + 3600,
    }
}

fn sample_request(id: &str) -> ExecutionRequest {
    let text = "Criterion holds";
    ExecutionRequest {
        schema_version: EXECUTION_SCHEMA_VERSION.to_string(),
        request_id: id.to_string(),
        provider: PROVIDER_HOSTED_SQL.to_string(),
        identity: TaskIdentity {
            account: "acme".to_string(),
            source_id: "home-repo".to_string(),
            task_id: "HDB-1".to_string(),
            incarnation: Some("inc-1".to_string()),
        },
        task_revision: REVISION.to_string(),
        criterion: CriterionBinding {
            criterion_hash: criterion_identity(text),
            criterion_text: text.to_string(),
            criterion_index: Some(1),
        },
        requester: requester(),
        effective_actor: effective(),
        delegation: Some(delegation()),
        route: ExecutionRoute::ReferenceHarness,
        destination: "reference-harness".to_string(),
        limits: ExecutionLimits {
            max_deliveries: 5,
            deadline_unix: NOW + 3600,
        },
        work_order_ref: None,
        context_capsule_id: None,
        issued_at_unix: NOW,
    }
}

fn current_for(request: &ExecutionRequest) -> CurrentBinding {
    CurrentBinding::new(
        REVISION,
        Some("inc-1".to_string()),
        vec![request.criterion.criterion_hash.clone()],
    )
}

fn service() -> (ExecutionService, Arc<SqliteOperationStore>) {
    let store = Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let source = context_hrn("acme", "BacklogSource", "home-repo").expect("source hrn");
    let service =
        ExecutionService::new(store.clone() as Arc<dyn OperationStore>, source).expect("service");
    (service, store)
}

#[path = "execution_receipts/authority.rs"]
mod authority;
#[path = "execution_receipts/cli.rs"]
mod cli;
#[path = "execution_receipts/replay.rs"]
mod replay;
