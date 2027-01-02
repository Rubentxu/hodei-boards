//! HDB-29 (AG-01) hosted-profile integration: journal-backed claims
//! with real succession fencing at the confirmation point, quarantine
//! from indeterminate operations, verified delegation bounded by both
//! authorities and the grant, washed hidden dependencies, and the
//! gated compat API eligibility/claim routes.
//!
//! The cases are split by responsibility under `hosted_claims/`:
//! contention (races and double reservation), recovery (lost
//! responses, indeterminate operations and provisional intents),
//! why (eligibility and why explanations) and authority (verified
//! delegation, the gated API and revocation at confirmation).
//! The shared fixtures stay in this root module.

use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::hosted::{
    EffectiveBundle, HostedAuthorizer, HostedCorpus, HostedGate, HostedQueryService,
    InMemoryCorpusLoader, PolicyBundleDraft, TrustedScope,
};
use hodei_boards::hosted_claims::{
    claim_principal, ClaimOperationOutcome, HostedClaimError, HostedClaimService,
    NextClaimOperationOutcome, ProvisionalOutcome,
};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards::interfaces::mcp::{call_hosted_tool, HostedToolCall};
use hodei_boards::task_claims::{
    build_next_candidates, build_why_reports, rank_next_candidates, NextCandidate,
};
use hodei_boards_backlog::claims::{now_unix, FileClaimStore};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{
    ClaimError, ClaimRequest, DelegationGrant, VerifiedPrincipal, PRINCIPAL_LOCAL,
    PRINCIPAL_SERVICE_ACCOUNT, PRINCIPAL_USER, PROVIDER_COMPATIBLE_FILE, PROVIDER_HOSTED_SQL,
};
use hodei_boards_store::{
    AuditOutboxEvent, AuditOutboxRecord, ConfirmOperation, ObservedOutcome, OpStoreError,
    OperationRecord, OperationState, OperationStore, OperationalReceipt, OperationalReceiptInput,
    PrepareOperation, ProjectionHead, QueuedOperation, RebuildProjection, SourceProfile,
    SqliteOperationStore, WriterLease,
};
use hodei_hrn::Hrn;
use serde_json::{json, Value};
use tower::ServiceExt;

struct TestAuthenticator;

fn claims_for(account: &str, kind: &str, name: &str) -> PrincipalClaims {
    PrincipalClaims::new(
        PrincipalId::new(format!("hrn:hodei:iam:global:{account}:{kind}/{name}")).expect("subject"),
        AccountId::new(account).expect("account"),
    )
    .with_attributes(BTreeMap::new())
}

#[async_trait]
impl PrincipalAuthenticator for TestAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        let token = match credentials {
            Credentials::Bearer(token) => token.as_str(),
            _ => return Err(AuthenticationError::MissingCredentials),
        };
        match token {
            "alice" => Ok(claims_for("acme", "User", "alice")),
            "bob" => Ok(claims_for("acme", "User", "bob")),
            "carol" => Ok(claims_for("other", "User", "carol")),
            "ingest" => Ok(claims_for("acme", "ServiceAccount", "ingest")),
            token if token.starts_with("user") => Ok(claims_for("acme", "User", token)),
            _ => Err(AuthenticationError::InvalidCredentials),
        }
    }
}

async fn context_for(token: &str) -> VerifiedContext {
    let principal = verify_principal(&TestAuthenticator, &Credentials::bearer(token))
        .await
        .expect("verified principal");
    VerifiedContext::from_principal(principal)
}

const POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
"#;

fn effective() -> EffectiveBundle {
    PolicyBundleDraft::new("rev1", None, POLICY)
        .publish()
        .expect("valid bundle")
}

fn source_hrn() -> Hrn {
    Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-main",
    )
    .expect("source hrn")
}

fn scope() -> TrustedScope {
    TrustedScope::new("acme", None, source_hrn()).expect("trusted scope")
}

fn authorizer() -> Arc<HostedAuthorizer> {
    Arc::new(HostedAuthorizer::new(effective()))
}

fn task(id: &str, title: &str, status: &str, deps: &[&str]) -> Task {
    Task {
        id: id.to_string(),
        title: title.to_string(),
        status: status.to_string(),
        dependencies: deps.iter().map(|dep| dep.to_string()).collect(),
        ..Task::default()
    }
}

fn config() -> BacklogConfig {
    BacklogConfig {
        statuses: vec!["To Do".to_string(), "Done".to_string()],
        task_prefix: Some("HDB".to_string()),
        ..BacklogConfig::default()
    }
}

fn claim_ref(task_id: &str) -> String {
    format!("claim:{}", sha256_hex(task_id.as_bytes()))
}

fn prepare(key: &str, writer: &str, generation: i64) -> PrepareOperation {
    prepare_for("HDB-1", key, writer, generation)
}

fn prepare_for(task_id: &str, key: &str, writer: &str, generation: i64) -> PrepareOperation {
    PrepareOperation {
        idempotency_key: key.to_string(),
        source_key: source_hrn().canonical(),
        ref_name: claim_ref(task_id),
        payload: format!("payload-{key}").into_bytes(),
        profile: SourceProfile::ServiceManaged,
        expected_old_ref_value: None,
        writer_id: writer.to_string(),
        generation,
    }
}

fn grant_for(resources: &[&str], expires: i64) -> DelegationGrant {
    DelegationGrant {
        grant_id: "grant-hdb29-1".to_string(),
        executor_subject: "hrn:hodei:iam:global:acme:ServiceAccount/ingest".to_string(),
        executor_kind: PRINCIPAL_SERVICE_ACCOUNT.to_string(),
        executor_account: Some("acme".to_string()),
        delegator_subject: "hrn:hodei:iam:global:acme:User/alice".to_string(),
        delegator_kind: PRINCIPAL_USER.to_string(),
        delegator_account: Some("acme".to_string()),
        account: "acme".to_string(),
        actions: vec!["claim".to_string()],
        resources: resources.iter().map(|value| value.to_string()).collect(),
        expires_at_unix: expires,
    }
}

fn register_source(
    registry: &Arc<hodei_boards::registry::RegistryService>,
    context: &VerifiedContext,
) {
    use hodei_boards::registry::{RegisterProject, RegisterSource};
    use hodei_boards_core::{AuthorityMode, CanonicalLocation, SourceCapabilities, SourceId};
    let source_id = SourceId::new("src-main").expect("source id");
    registry
        .register_source(
            context,
            RegisterSource {
                source_id: source_id.clone(),
                canonical_location: CanonicalLocation::new(format!(
                    "mem://{}/{}",
                    context.account(),
                    "src-main"
                ))
                .expect("location"),
                authority_mode: AuthorityMode::Owner,
                capabilities: SourceCapabilities::read_write(),
            },
        )
        .expect("register source");
    registry
        .register_project(
            context,
            RegisterProject {
                project_path: "proj-main".to_string(),
                name: "proj-main".to_string(),
                owner_source: source_id,
                repositories: vec![],
            },
        )
        .expect("register project");
}

fn scratch_project() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!("hdb29-gate-{}-{nanos}", std::process::id()));
    for dir in [
        "backlog/tasks",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("dirs");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"Gate Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("config");
    fs::write(
        root.join("backlog/tasks/task-1 - Alpha.md"),
        "---\nid: TASK-1\ntitle: Alpha\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nAlpha body.\n",
    )
    .expect("task");
    root
}

async fn gated_call(
    app: axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:6420")
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json");
    let payload = body
        .map(|value| Body::from(value.to_string()))
        .unwrap_or_else(Body::empty);
    let response = app
        .oneshot(builder.body(payload).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Deterministic network-edge fake (HDB-78): delegates to a real
/// inner store, but can simulate a provider that does not respond
/// (`down`) and a prepare whose response is lost after the journal
/// committed (`lose_prepare_response`). Counts real prepare calls
/// so tests can prove recovery never re-emits.
struct FlakyStore {
    inner: Arc<dyn OperationStore>,
    down: AtomicBool,
    lose_prepare_response: AtomicBool,
    prepare_calls: AtomicUsize,
}

impl FlakyStore {
    fn gate(&self) -> Result<(), OpStoreError> {
        if self.down.load(Ordering::SeqCst) {
            Err(OpStoreError::Backend("service not responding".to_string()))
        } else {
            Ok(())
        }
    }

    fn prepare_count(&self) -> usize {
        self.prepare_calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl OperationStore for FlakyStore {
    async fn prepare_and_enqueue_audit(
        &self,
        request: PrepareOperation,
        audit: Option<AuditOutboxEvent>,
    ) -> Result<OperationRecord, OpStoreError> {
        self.gate()?;
        self.prepare_calls.fetch_add(1, Ordering::SeqCst);
        let result = self.inner.prepare_and_enqueue_audit(request, audit).await;
        if result.is_ok() && self.lose_prepare_response.swap(false, Ordering::SeqCst) {
            return Err(OpStoreError::Backend(
                "response lost after journal commit".to_string(),
            ));
        }
        result
    }

    async fn get(&self, idempotency_key: &str) -> Result<Option<OperationRecord>, OpStoreError> {
        self.gate()?;
        self.inner.get(idempotency_key).await
    }

    async fn receipt(
        &self,
        idempotency_key: &str,
    ) -> Result<hodei_boards_store::Receipt, OpStoreError> {
        self.gate()?;
        self.inner.receipt(idempotency_key).await
    }

    async fn confirm_and_enqueue_audit(
        &self,
        confirmation: ConfirmOperation,
        audit: Option<AuditOutboxEvent>,
    ) -> Result<OperationRecord, OpStoreError> {
        self.gate()?;
        self.inner
            .confirm_and_enqueue_audit(confirmation, audit)
            .await
    }

    async fn fail(
        &self,
        idempotency_key: &str,
        writer_id: &str,
        generation: i64,
        reason: &str,
    ) -> Result<OperationRecord, OpStoreError> {
        self.gate()?;
        self.inner
            .fail(idempotency_key, writer_id, generation, reason)
            .await
    }

    async fn mark_indeterminate(
        &self,
        idempotency_key: &str,
        writer_id: &str,
        generation: i64,
        reason: &str,
    ) -> Result<OperationRecord, OpStoreError> {
        self.gate()?;
        self.inner
            .mark_indeterminate(idempotency_key, writer_id, generation, reason)
            .await
    }

    async fn reconcile(
        &self,
        idempotency_key: &str,
        observed: ObservedOutcome,
    ) -> Result<OperationRecord, OpStoreError> {
        self.gate()?;
        self.inner.reconcile(idempotency_key, observed).await
    }

    async fn acquire_writer(
        &self,
        source_key: &str,
        ref_name: &str,
        writer_id: &str,
        expected: Option<WriterLease>,
        lease_expires_at_unix: i64,
    ) -> Result<WriterLease, OpStoreError> {
        self.gate()?;
        self.inner
            .acquire_writer(
                source_key,
                ref_name,
                writer_id,
                expected,
                lease_expires_at_unix,
            )
            .await
    }

    async fn release_writer(
        &self,
        source_key: &str,
        ref_name: &str,
        writer_id: &str,
        generation: i64,
        released_at_unix: i64,
    ) -> Result<WriterLease, OpStoreError> {
        self.gate()?;
        self.inner
            .release_writer(
                source_key,
                ref_name,
                writer_id,
                generation,
                released_at_unix,
            )
            .await
    }

    async fn current_writer(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<WriterLease>, OpStoreError> {
        self.gate()?;
        self.inner.current_writer(source_key, ref_name).await
    }

    async fn unresolved(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Vec<OperationRecord>, OpStoreError> {
        self.gate()?;
        self.inner.unresolved(source_key, ref_name).await
    }

    async fn queued(&self, idempotency_key: &str) -> Result<Option<QueuedOperation>, OpStoreError> {
        self.gate()?;
        self.inner.queued(idempotency_key).await
    }

    async fn pending_queue(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Vec<QueuedOperation>, OpStoreError> {
        self.gate()?;
        self.inner.pending_queue(source_key, ref_name).await
    }

    async fn confirmed_head(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<String>, OpStoreError> {
        self.gate()?;
        self.inner.confirmed_head(source_key, ref_name).await
    }

    async fn mark_published(&self, idempotency_key: &str) -> Result<OperationRecord, OpStoreError> {
        self.gate()?;
        self.inner.mark_published(idempotency_key).await
    }

    async fn record_operational_receipt(
        &self,
        input: OperationalReceiptInput,
    ) -> Result<OperationalReceipt, OpStoreError> {
        self.gate()?;
        self.inner.record_operational_receipt(input).await
    }

    async fn operational_receipt(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<OperationalReceipt>, OpStoreError> {
        self.gate()?;
        self.inner.operational_receipt(idempotency_key).await
    }

    async fn rebuild_projection(
        &self,
        rebuild: RebuildProjection,
    ) -> Result<ProjectionHead, OpStoreError> {
        self.gate()?;
        self.inner.rebuild_projection(rebuild).await
    }

    async fn projection(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<ProjectionHead>, OpStoreError> {
        self.gate()?;
        self.inner.projection(source_key, ref_name).await
    }

    async fn clear_projection(&self, source_key: &str, ref_name: &str) -> Result<(), OpStoreError> {
        self.gate()?;
        self.inner.clear_projection(source_key, ref_name).await
    }

    async fn enqueue_audit(
        &self,
        event: AuditOutboxEvent,
    ) -> Result<AuditOutboxRecord, OpStoreError> {
        self.gate()?;
        self.inner.enqueue_audit(event).await
    }

    async fn pending_audit(&self) -> Result<Vec<AuditOutboxRecord>, OpStoreError> {
        self.gate()?;
        self.inner.pending_audit().await
    }

    async fn audit_event(&self, event_id: &str) -> Result<Option<AuditOutboxRecord>, OpStoreError> {
        self.gate()?;
        self.inner.audit_event(event_id).await
    }

    async fn mark_audit_delivered(
        &self,
        event_id: &str,
        delivery_ref: &str,
    ) -> Result<AuditOutboxRecord, OpStoreError> {
        self.gate()?;
        self.inner
            .mark_audit_delivered(event_id, delivery_ref)
            .await
    }
}

fn flaky(inner: Arc<dyn OperationStore>) -> Arc<FlakyStore> {
    Arc::new(FlakyStore {
        inner,
        down: AtomicBool::new(false),
        lose_prepare_response: AtomicBool::new(false),
        prepare_calls: AtomicUsize::new(0),
    })
}

// --- HDB-85 (DIST-AG1): coordinated next claim over the journal ---

const NEXT_POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
"#;

fn next_authorizer() -> Arc<HostedAuthorizer> {
    let bundle = PolicyBundleDraft::new("rev-next", None, NEXT_POLICY)
        .publish()
        .expect("valid next bundle");
    Arc::new(HostedAuthorizer::new(bundle))
}

fn next_task(id: &str, priority: &str, deps: &[&str]) -> Task {
    let mut task = task(id, &format!("Title {id}"), "To Do", deps);
    task.priority = Some(priority.to_string());
    task
}

async fn ranked_next(
    service: &HostedClaimService,
    context: &VerifiedContext,
    tasks: &[Task],
) -> Vec<NextCandidate> {
    let mut reports = Vec::new();
    for candidate in tasks {
        reports.push(
            service
                .explain_eligibility(context, &scope(), candidate, tasks, &config(), 1_000, None)
                .await
                .expect("explain candidate"),
        );
    }
    rank_next_candidates(build_next_candidates(tasks, &reports, &config()))
}

#[path = "hosted_claims/authority.rs"]
mod authority;
#[path = "hosted_claims/contention.rs"]
mod contention;
#[path = "hosted_claims/delegation.rs"]
mod delegation;
#[path = "hosted_claims/quota.rs"]
mod quota;
#[path = "hosted_claims/recovery.rs"]
mod recovery;
#[path = "hosted_claims/why.rs"]
mod why;
