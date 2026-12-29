//! Typed execution requests, delivery receipts and the deterministic
//! reference executor (HDB-35 / INT-01).
//!
//! Boards owns exactly three things here: the `ExecutionRequest`
//! contract it emits, the delivery states and receipts it observes,
//! and projections over them. It never coordinates a run. The typed
//! separation is deliberate and total:
//!
//! - `WorkItem` identity is [`crate::TaskIdentity`] (account, source, visible
//!   task, persisted incarnation); the visible ID alone is never a
//!   complete identity.
//! - `ExecutionRequest` is Boards' own idempotent contract, bound to
//!   one task revision and one acceptance criterion, naming the
//!   requester, the effective actor, a verified delegation when one
//!   exists, exactly one destination route and the authorized limits.
//! - `WorkOrderRef` is a Factory-owned reference Boards only links.
//!   `WorkOrderSpec` survives solely as the exchange name
//!   ([`WORK_ORDER_SPEC_EXCHANGE_NAME`]): the authority over an
//!   admitted work order belongs to Factory, and nothing in this
//!   module coordinates one.
//! - `RunRef` is a runtime-owned reference Boards only records.
//!
//! Delivery state is derived from observed receipts only: `pending`,
//! `admitted`, `rejected`. `unknown-result` is a Boards-side overlay
//! for "delivered, response not yet reconciled"; it is never carried
//! by a receipt. Receiving a result receipt never widens permissions
//! and never accredits a criterion by itself: that judgement stays
//! with the evidence rules (HDB-31), and this module never moves a
//! task to `Done`.
//!
//! Receipt binding is fail-closed and oracle-free: a receipt whose
//! tenant, source, task, incarnation, revision, criterion, work
//! order or actor does not echo the stored request is rejected with
//! a value-free code; a receipt that echoes the request faithfully
//! but whose revision or criterion is no longer current is kept as
//! history and accredits nothing current.
//!
//! # Layering (HDB-183)
//!
//! - `request` — the typed request contract Boards emits: route,
//!   work-order and criterion bindings, limits and validation.
//! - `receipt` — delivery receipts, their validation, the
//!   binding judgement against the stored request and the
//!   derived delivery state.
//! - `reference_executor` — the deterministic in-process
//!   consumer of the request contract.
//!
//! This facade keeps the shared contract error and hygiene
//! helpers, plus re-exports of every submodule item at its
//! original path.

use std::fmt;

use crate::claims::VerifiedPrincipal;

mod receipt;
mod reference_executor;
mod request;

pub use receipt::{
    derive_delivery_state, evaluate_receipt, latest_result_receipt, CurrentBinding, DeliveryState,
    ExecutionReceipt, ReceiptKind, ReceiptRejectionCode, ReceiptVerdict, RunRef,
    EXECUTION_RECEIPT_SCHEMA_VERSION, MAX_RECEIPT_SEQUENCE,
};
pub use reference_executor::{ConsumedRequest, ReferenceExecutor, REFERENCE_RUNTIME};
pub use request::{
    CriterionBinding, ExecutionLimits, ExecutionRequest, ExecutionRoute, WorkOrderRef,
    EXECUTION_ACTION, EXECUTION_SCHEMA_VERSION, MAX_DELIVERIES_CAP, WORK_ORDER_AUTHORITY,
    WORK_ORDER_SPEC_EXCHANGE_NAME,
};

const MAX_ID_LEN: usize = 256;
const MAX_TEXT_LEN: usize = 2048;
const MAX_REF_LEN: usize = 512;

fn is_clean_token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && !value.chars().any(|c| c.is_control() || c.is_whitespace())
        && value.trim() == value
}

fn is_optional_clean(value: &Option<String>, max: usize) -> bool {
    value
        .as_deref()
        .is_none_or(|text| is_clean_token(text, max))
}

/// Failure of execution contract validation. Field paths only: no
/// value from another scope ever appears here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionError {
    /// A field failed hygiene or a cross-field invariant.
    InvalidField(&'static str),
    /// The DTO schema version is not interpreted here.
    UnsupportedVersion(String),
    /// A presented delegation did not verify; the reason is the
    /// shared claim-contract reason, without grant content.
    DelegationDenied(&'static str),
}

impl fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidField(field) => write!(f, "invalid execution field {field}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported execution schema {version}")
            }
            Self::DelegationDenied(reason) => write!(f, "delegation denied: {reason}"),
        }
    }
}

impl std::error::Error for ExecutionError {}

fn invalid(field: &'static str) -> ExecutionError {
    ExecutionError::InvalidField(field)
}

fn check_principal_hygiene(
    principal: &VerifiedPrincipal,
    field: &'static str,
) -> Result<(), ExecutionError> {
    if principal.subject.is_empty()
        || principal.subject.len() > 2048
        || principal.subject.chars().any(char::is_control)
    {
        return Err(invalid(field));
    }
    if !crate::claims::is_principal_kind(&principal.kind) {
        return Err(invalid(field));
    }
    if let Some(account) = &principal.account {
        if account.is_empty() || account.len() > 2048 || account.chars().any(char::is_control) {
            return Err(invalid(field));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claims::{
        DelegationGrant, PRINCIPAL_SERVICE_ACCOUNT, PRINCIPAL_USER, PROVIDER_HOSTED_SQL,
    };
    use crate::evidence::{criterion_identity, ExecutionResult};
    use crate::extension::TaskIdentity;

    const NOW: i64 = 1_900_000_000;
    const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn principal(subject: &str, kind: &str) -> VerifiedPrincipal {
        VerifiedPrincipal {
            subject: subject.to_string(),
            kind: kind.to_string(),
            account: Some("acme".to_string()),
        }
    }

    fn requester() -> VerifiedPrincipal {
        principal("hrn:hodei:iam:global:acme:User/alice", PRINCIPAL_USER)
    }

    fn effective() -> VerifiedPrincipal {
        principal(
            "hrn:hodei:iam:global:acme:ServiceAccount/runner",
            PRINCIPAL_SERVICE_ACCOUNT,
        )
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

    fn sample_request() -> ExecutionRequest {
        let text = "Criterion holds";
        ExecutionRequest {
            schema_version: EXECUTION_SCHEMA_VERSION.to_string(),
            request_id: "exec-1".to_string(),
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
            destination: REFERENCE_RUNTIME.to_string(),
            limits: ExecutionLimits {
                max_deliveries: 3,
                deadline_unix: NOW + 3600,
            },
            work_order_ref: None,
            context_capsule_id: Some("capsule-1".to_string()),
            issued_at_unix: NOW,
        }
    }

    fn current() -> CurrentBinding {
        let request = sample_request();
        CurrentBinding::new(
            REVISION,
            Some("inc-1".to_string()),
            vec![request.criterion.criterion_hash.clone()],
        )
    }

    #[test]
    fn request_validates_and_digest_is_stable() {
        let request = sample_request();
        request.validate(true, NOW).expect("valid request");
        assert_eq!(request.digest(), request.digest());
        let mut tampered = sample_request();
        tampered.criterion.criterion_text = "Criterion holds!".to_string();
        assert!(tampered.validate(true, NOW).is_err());
    }

    #[test]
    fn delegation_must_verify_against_effective_actor_and_authority() {
        let request = sample_request();
        // Without the delegator-authority judgement it fails closed.
        assert!(matches!(
            request.validate(false, NOW),
            Err(ExecutionError::DelegationDenied(_))
        ));
        let mut wrong_executor = sample_request();
        wrong_executor
            .delegation
            .as_mut()
            .expect("grant")
            .executor_subject = "hrn:hodei:iam:global:acme:ServiceAccount/other".to_string();
        assert!(wrong_executor.validate(true, NOW).is_err());
        let mut expired = sample_request();
        expired.delegation.as_mut().expect("grant").expires_at_unix = NOW - 1;
        assert!(expired.validate(true, NOW).is_err());
    }

    #[test]
    fn work_order_ref_exists_only_on_factory_route() {
        let mut factory = sample_request();
        factory.route = ExecutionRoute::Factory;
        factory.destination = "factory".to_string();
        factory.work_order_ref = Some(WorkOrderRef::factory("wo-7"));
        factory.validate(true, NOW).expect("factory route valid");
        let mut mislabeled = sample_request();
        mislabeled.work_order_ref = Some(WorkOrderRef::factory("wo-7"));
        assert!(mislabeled.validate(true, NOW).is_err());
        assert_eq!(WORK_ORDER_SPEC_EXCHANGE_NAME, "WorkOrderSpec");
    }

    #[test]
    fn harness_deduplicates_by_identity_and_counts_deliveries_apart_from_effects() {
        let request = sample_request();
        let mut harness = ReferenceExecutor::new();
        let first = harness.consume(&request, true, 1, NOW);
        let second = harness.consume(&request, true, 2, NOW);
        assert_eq!(first, second);
        assert_eq!(first.len(), 2);
        assert_eq!(first[1].kind, ReceiptKind::Result);
        assert_eq!(first[1].result, Some(ExecutionResult::Pass));
        assert_eq!(harness.delivery_count("exec-1"), 2);
        assert_eq!(harness.effect_count("exec-1"), 1);
        let looked_up = harness.lookup("exec-1").expect("known request");
        assert_eq!(looked_up, first.as_slice());
        assert_eq!(harness.delivery_count("exec-1"), 2);
    }

    #[test]
    fn harness_rejects_factory_route_without_impersonating_factory() {
        let mut request = sample_request();
        request.route = ExecutionRoute::Factory;
        request.destination = "factory".to_string();
        let mut harness = ReferenceExecutor::new();
        let receipts = harness.consume(&request, true, 1, NOW);
        assert_eq!(receipts[0].kind, ReceiptKind::Rejected);
        assert_eq!(
            receipts[0].reason.as_deref(),
            Some("route-not-served-by-reference-harness")
        );
        assert_eq!(harness.effect_count("exec-1"), 0);
    }

    #[test]
    fn evaluate_distinguishes_current_historical_and_rejected_without_oracles() {
        let request = sample_request();
        let mut harness = ReferenceExecutor::new();
        let receipts = harness.consume(&request, true, 1, NOW);
        let result = &receipts[1];
        assert_eq!(
            evaluate_receipt(&request, result, &current(), true, NOW),
            Ok(ReceiptVerdict::Current)
        );
        // Revision moved on: faithful echo, now historical.
        let moved = CurrentBinding::new(
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            Some("inc-1".to_string()),
            current().criterion_hashes,
        );
        assert_eq!(
            evaluate_receipt(&request, result, &moved, true, NOW),
            Ok(ReceiptVerdict::Historical)
        );
        // Criterion edited away: historical.
        let edited = CurrentBinding::new(REVISION, Some("inc-1".to_string()), vec![]);
        assert_eq!(
            evaluate_receipt(&request, result, &edited, true, NOW),
            Ok(ReceiptVerdict::Historical)
        );
        // Foreign tenant and foreign source get the same code: no oracle.
        let mut foreign_tenant = result.clone();
        foreign_tenant.identity.account = "other-tenant".to_string();
        let mut foreign_source = result.clone();
        foreign_source.identity.source_id = "other-repo".to_string();
        assert_eq!(
            evaluate_receipt(&request, &foreign_tenant, &current(), true, NOW),
            Err(ReceiptRejectionCode::BindingMismatch)
        );
        assert_eq!(
            evaluate_receipt(&request, &foreign_source, &current(), true, NOW),
            evaluate_receipt(&request, &foreign_tenant, &current(), true, NOW)
        );
        // Foreign incarnation and foreign actor likewise never current.
        let mut foreign_incarnation = result.clone();
        foreign_incarnation.identity.incarnation = Some("inc-9".to_string());
        assert_eq!(
            evaluate_receipt(&request, &foreign_incarnation, &current(), true, NOW),
            Err(ReceiptRejectionCode::BindingMismatch)
        );
        let mut foreign_actor = result.clone();
        foreign_actor.issuer = principal(
            "hrn:hodei:iam:global:acme:ServiceAccount/intruder",
            PRINCIPAL_SERVICE_ACCOUNT,
        );
        assert_eq!(
            evaluate_receipt(&request, &foreign_actor, &current(), true, NOW),
            Err(ReceiptRejectionCode::ActorMismatch)
        );
        // A foreign requester echo never binds either.
        let mut foreign_requester = result.clone();
        foreign_requester.requester =
            principal("hrn:hodei:iam:global:acme:User/mallory", PRINCIPAL_USER);
        assert_eq!(
            evaluate_receipt(&request, &foreign_requester, &current(), true, NOW),
            Err(ReceiptRejectionCode::BindingMismatch)
        );
        // Another request's receipt never answers this request.
        let mut other_request = result.clone();
        other_request.request_id = "exec-2".to_string();
        assert_eq!(
            evaluate_receipt(&request, &other_request, &current(), true, NOW),
            Err(ReceiptRejectionCode::BindingMismatch)
        );
    }

    #[test]
    fn delivery_state_tolerates_out_of_order_receipts() {
        let request = sample_request();
        let mut harness = ReferenceExecutor::new();
        let receipts = harness.consume(&request, true, 1, NOW);
        let reversed = vec![receipts[1].clone(), receipts[0].clone()];
        assert_eq!(derive_delivery_state(&reversed), DeliveryState::Admitted);
        assert_eq!(
            latest_result_receipt(&reversed).map(|r| r.sequence),
            Some(2)
        );
        assert_eq!(derive_delivery_state(&[]), DeliveryState::Pending);
    }

    #[test]
    fn invented_work_order_on_non_factory_route_never_binds() {
        // Reference route: a receipt inventing a Factory work order
        // the request never named is a binding mismatch, never a
        // current association with a false Factory link.
        let request = sample_request();
        let mut harness = ReferenceExecutor::new();
        let mut receipts = harness.consume(&request, true, 1, NOW);
        receipts[1].work_order_ref = Some(WorkOrderRef::factory("wo-fake-never-admitted"));
        assert_eq!(
            evaluate_receipt(&request, &receipts[1], &current(), true, NOW),
            Err(ReceiptRejectionCode::BindingMismatch)
        );
        // External-runner route: same fail-closed rule.
        let mut external = request.clone();
        external.route = ExecutionRoute::ExternalRunner;
        external.destination = "external-runner".to_string();
        assert_eq!(
            evaluate_receipt(&external, &receipts[1], &current(), true, NOW),
            Err(ReceiptRejectionCode::BindingMismatch)
        );
    }

    #[test]
    fn factory_route_receipt_may_carry_work_order_assigned_after_issuance() {
        // Factory may admit and assign the work order after the
        // request was issued without one; that link still binds.
        let mut request = sample_request();
        request.route = ExecutionRoute::Factory;
        request.destination = "factory".to_string();
        let mut harness = ReferenceExecutor::new();
        let mut receipts = harness.consume(&sample_request(), true, 1, NOW);
        receipts[1].work_order_ref = Some(WorkOrderRef::factory("wo-assigned-later"));
        assert_eq!(
            evaluate_receipt(&request, &receipts[1], &current(), true, NOW),
            Ok(ReceiptVerdict::Current)
        );
        // But a Factory receipt naming a different work order than
        // the linked one still mismatches.
        let mut linked = request.clone();
        linked.work_order_ref = Some(WorkOrderRef::factory("wo-7"));
        assert_eq!(
            evaluate_receipt(&linked, &receipts[1], &current(), true, NOW),
            Err(ReceiptRejectionCode::BindingMismatch)
        );
    }

    #[test]
    fn receipt_sequence_boundary_is_the_shared_limit() {
        let request = sample_request();
        let mut harness = ReferenceExecutor::new();
        let mut receipts = harness.consume(&request, true, 1, NOW);
        receipts[1].sequence = MAX_RECEIPT_SEQUENCE;
        receipts[1].receipt_id = format!("{}-at-boundary", receipts[1].receipt_id);
        receipts[1]
            .validate()
            .expect("sequence at the bound is valid");
        assert_eq!(
            evaluate_receipt(&request, &receipts[1], &current(), true, NOW),
            Ok(ReceiptVerdict::Current)
        );
        receipts[1].sequence = MAX_RECEIPT_SEQUENCE + 1;
        assert_eq!(
            receipts[1].validate(),
            Err(ExecutionError::InvalidField("sequence"))
        );
        assert_eq!(
            evaluate_receipt(&request, &receipts[1], &current(), true, NOW),
            Err(ReceiptRejectionCode::Malformed)
        );
    }

    #[test]
    fn result_receipt_without_run_is_malformed() {
        let request = sample_request();
        let mut harness = ReferenceExecutor::new();
        let mut receipts = harness.consume(&request, true, 1, NOW);
        receipts[1].run_ref = None;
        assert_eq!(
            evaluate_receipt(&request, &receipts[1], &current(), true, NOW),
            Err(ReceiptRejectionCode::Malformed)
        );
    }
}
