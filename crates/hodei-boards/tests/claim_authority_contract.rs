//! HDB-113 [Boards][R2-DT-12] claim-authority contract suite.
//!
//! `explain_task` and `claim_next` no longer touch `FileClaimStore`
//! directly: they consume the minimal [`ClaimAuthority`] contract
//! (current record, one claim attempt, provider and scope
//! visibility), implemented here by the compatible file store and
//! mirrored, operation for operation, by the hosted SQL service
//! (`HostedClaimService`). This suite is the contract test for that
//! seam: the same scenario — one winner under contention, expiry
//! succession, and an old generation rejected afterwards — runs
//! against every compatible provider and asserts the same core
//! outcomes (`Contended`, generation 2 after expiry,
//! `StaleGeneration` for the fenced token) through shared assertion
//! helpers over normalized `ClaimError` values.
//!
//! Acceptance mapping:
//!
//! - AC1: `local_file_authority_contract` and
//!   `hosted_sql_authority_contract` run the identical scenario over
//!   the file provider and the hosted journal provider.
//! - AC2: `read_error_is_never_free_and_writes_no_local_reservation`
//!   and `corrupt_record_is_never_free` prove a failed read is an
//!   error, never a free scope; `hosted_authority_down_never_degrades_
//!   to_local_reservation` proves a down hosted authority errors
//!   without inventing a local exclusive reservation.
//! - AC3: the short worktree journey of HDB-110
//!   (`tests/convergence_dist_qa2.rs`) is unchanged and must stay
//!   green; scope reach is asserted here per provider — the bare
//!   local file authority declares `local`, the hosted authority
//!   declares `shared-service` — while `shared-clone` (sibling
//!   worktrees of one clone) is the file authority's declared reach
//!   whenever the project pins a Git checkout identity, as the
//!   HDB-110 journey demonstrates end to end through the binary.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::hosted::{EffectiveBundle, HostedAuthorizer, PolicyBundleDraft, TrustedScope};
use hodei_boards::hosted_claims::{HostedClaimError, HostedClaimService};
use hodei_boards::task_claims::{
    claim_next_with_authority, claim_task_with_authority, explain_task_with_authority,
    ClaimAuthority,
};
use hodei_boards_backlog::claims::{
    ClaimStoreError, FileClaimStore, CLAIM_SCOPE_LOCAL, CLAIM_SCOPE_SHARED_SERVICE,
    CLAIM_SCOPE_UNKNOWN,
};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::project::{ConfigLocation, ProjectContext};
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{ClaimError, ClaimRecord, PROVIDER_COMPATIBLE_FILE, PROVIDER_HOSTED_SQL};
use hodei_boards_store::{
    AuditOutboxEvent, AuditOutboxRecord, ConfirmOperation, ObservedOutcome, OpStoreError,
    OperationRecord, OperationStore, OperationalReceipt, OperationalReceiptInput, PrepareOperation,
    ProjectionHead, QueuedOperation, RebuildProjection, Receipt, SqliteOperationStore, WriterLease,
};
use hodei_hrn::Hrn;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Temporary scenario directory, removed on drop even on panic.
struct TempGuard {
    path: PathBuf,
}

impl TempGuard {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |delta| delta.as_nanos());
        let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "hodei-boards-hdb113-{tag}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("backlog/tasks")).expect("scenario dir");
        Self { path }
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn task(id: &str) -> Task {
    Task {
        id: id.to_string(),
        title: format!("Title {id}"),
        status: "To Do".to_string(),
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

/// Synthesized project context over one temporary backlog directory
/// (no Git checkout pinned: the file authority is `local`).
fn project(root: &Path) -> ProjectContext {
    ProjectContext {
        root: root.to_path_buf(),
        backlog_dir_name: "backlog".to_string(),
        backlog_path: root.join("backlog"),
        config_path: root.join("backlog/config.yml"),
        config_source: ConfigLocation::Folder,
        config: config(),
        config_written: false,
        checkout: None,
    }
}

// Shared contract assertions over normalized core outcomes. Both
// provider scenarios below map their provider error into
// `ClaimError` and then assert exactly these facts, so a provider
// that changed the winner, the succession rule or the fencing
// verdict fails the same helper whichever backend it runs on.

fn assert_first_claim_wins(first: &ClaimRecord, provider: &str) {
    assert_eq!(first.generation, 1, "first claim mints generation 1");
    assert_eq!(first.provider, provider, "record names its provider");
    assert_eq!(first.status, "active");
}

fn assert_contended(error: &ClaimError) {
    assert!(
        matches!(error, ClaimError::Contended { generation: 1, .. }),
        "competing claim must contend at generation 1, got {error:?}"
    );
}

fn assert_succession_after_expiry(second: &ClaimRecord, provider: &str) {
    assert_eq!(
        second.generation, 2,
        "successor after expiry continues the monotonic sequence"
    );
    assert_eq!(second.provider, provider);
}

fn assert_stale_generation(error: &ClaimError) {
    assert!(
        matches!(
            error,
            ClaimError::StaleGeneration {
                current: 2,
                presented: 1
            }
        ),
        "old generation must be fenced as stale, got {error:?}"
    );
}

fn as_claim_error(error: ClaimStoreError) -> ClaimError {
    match error {
        ClaimStoreError::Claim(error) => error,
        other => panic!("expected a claim-contract error, got {other:?}"),
    }
}

fn as_hosted_claim_error(error: HostedClaimError) -> ClaimError {
    match error {
        HostedClaimError::Claim(error) => error,
        other => panic!("expected a claim-contract error, got {other:?}"),
    }
}

/// AC1 (local provider): the file authority behind
/// `ClaimAuthority` — one winner, expiry succession to generation
/// 2, and the generation-1 token fenced at renew, release and
/// mutation confirmation afterwards.
#[test]
fn local_file_authority_contract() {
    let guard = TempGuard::new("local-contract");
    let project = project(&guard.path);
    let authority = FileClaimStore::new(project.backlog_path.clone());
    let authority: &dyn ClaimAuthority = &authority;
    assert_eq!(authority.provider(), PROVIDER_COMPATIBLE_FILE);
    assert_eq!(
        authority.scope_visibility(),
        CLAIM_SCOPE_LOCAL,
        "a bare backlog path carries no shared anchor: local reach"
    );

    let task = task("HDB-1");
    let visible = [task.clone()];

    let first =
        claim_task_with_authority(authority, &task, "alice", 60, 1_000).expect("alice claims");
    assert_first_claim_wins(&first, PROVIDER_COMPATIBLE_FILE);
    let old_token = first.token().expect("generation 1 token");

    // Contention: bob's competing claim loses while the lease lives,
    // and his explanation refuses instead of reporting free.
    let contended = claim_task_with_authority(authority, &task, "bob", 60, 1_010)
        .expect_err("bob contends with the live lease");
    assert_contended(&as_claim_error(contended));
    let bob_view =
        explain_task_with_authority(&project, &task, &visible, Some("bob"), 1_010, authority)
            .expect("bob explanation reads the live record");
    assert!(!bob_view.eligible, "held by alice: {bob_view:?}");
    assert_eq!(bob_view.claim_state, "held-by-other");
    assert_eq!(bob_view.provider, PROVIDER_COMPATIBLE_FILE);
    assert_eq!(bob_view.claim_scope_visibility, CLAIM_SCOPE_LOCAL);

    // Expiry: after the lease lapses bob succeeds at generation 2.
    let second = claim_task_with_authority(authority, &task, "bob", 60, 5_000)
        .expect("bob succeeds after expiry");
    assert_succession_after_expiry(&second, PROVIDER_COMPATIBLE_FILE);
    let second_token = second.token().expect("generation 2 token");

    // Old generation: alice's generation-1 token is fenced at every
    // mutation point, and no closure runs for it.
    let store = FileClaimStore::new(project.backlog_path.clone());
    assert_stale_generation(&as_claim_error(
        store.renew(&old_token, 60, 5_010).expect_err("stale renew"),
    ));
    assert_stale_generation(&as_claim_error(
        store.release(&old_token).expect_err("stale release"),
    ));
    let ran = Cell::new(false);
    let confirmed = store.confirm_mutation(&old_token, 5_010, None, || {
        ran.set(true);
        "mutated"
    });
    assert_stale_generation(&as_claim_error(confirmed.expect_err("stale confirmation")));
    assert!(!ran.get(), "a fenced token never runs the mutation");

    // The successor renews normally at its own generation.
    let renewed = store
        .renew(&second_token, 60, 5_020)
        .expect("successor renews");
    assert_eq!(renewed.generation, 2, "renew never changes generation");
}

// --- Hosted harness (mirrors tests/hosted_claims.rs) ---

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
        match credentials {
            Credentials::Bearer(token) if token == "alice" => {
                Ok(claims_for("acme", "User", "alice"))
            }
            Credentials::Bearer(token) if token == "bob" => Ok(claims_for("acme", "User", "bob")),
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
"#;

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
    let effective: EffectiveBundle = PolicyBundleDraft::new("rev1", None, POLICY)
        .publish()
        .expect("valid bundle");
    Arc::new(HostedAuthorizer::new(effective))
}

/// AC1 (hosted provider): the identical scenario over the journal
/// authority — one winner, expiry succession, old generation
/// fenced — with the hosted reach declared `shared-service`.
#[tokio::test]
async fn hosted_sql_authority_contract() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let service = HostedClaimService::new(store, authorizer());
    let alice = context_for("alice").await;
    let bob = context_for("bob").await;
    let task = task("HDB-1");
    let visible = [task.clone()];

    let first = service
        .claim(&alice, &scope(), "HDB-1", 60, 1_000, None, None)
        .await
        .expect("alice claims");
    assert_first_claim_wins(&first, PROVIDER_HOSTED_SQL);
    let old_token = first.token().expect("generation 1 token");

    let contended = service
        .claim(&bob, &scope(), "HDB-1", 60, 1_010, None, None)
        .await
        .expect_err("bob contends with the live lease");
    assert_contended(&as_hosted_claim_error(contended));
    let bob_view = service
        .explain_eligibility(&bob, &scope(), &task, &visible, &config(), 1_010, None)
        .await
        .expect("bob explanation reads the live record");
    assert!(!bob_view.eligible, "held by alice: {bob_view:?}");
    assert_eq!(bob_view.claim_state, "held-by-other");
    assert_eq!(bob_view.provider, PROVIDER_HOSTED_SQL);
    assert_eq!(
        bob_view.claim_scope_visibility, CLAIM_SCOPE_SHARED_SERVICE,
        "one journal authority for every connected clone"
    );

    let second = service
        .claim(&bob, &scope(), "HDB-1", 60, 5_000, None, None)
        .await
        .expect("bob succeeds after expiry");
    assert_succession_after_expiry(&second, PROVIDER_HOSTED_SQL);
    let second_token = second.token().expect("generation 2 token");

    assert_stale_generation(&as_hosted_claim_error(
        service
            .renew(&alice, &scope(), "HDB-1", &old_token, 60, 5_010)
            .await
            .expect_err("stale renew"),
    ));
    assert_stale_generation(&as_hosted_claim_error(
        service
            .release(&alice, &scope(), "HDB-1", &old_token)
            .await
            .expect_err("stale release"),
    ));
    assert_stale_generation(&as_hosted_claim_error(
        service
            .assert_confirmation(&scope(), "HDB-1", &old_token, 5_010, None)
            .await
            .expect_err("stale confirmation"),
    ));

    let renewed = service
        .renew(&bob, &scope(), "HDB-1", &second_token, 60, 5_020)
        .await
        .expect("successor renews");
    assert_eq!(renewed.generation, 2, "renew never changes generation");
}

/// Authority whose every read fails: the fail-closed double for
/// AC2. It stands in for an unavailable selected authority; the
/// paths under test must surface the error and write nothing.
struct FailingAuthority;

impl ClaimAuthority for FailingAuthority {
    fn current(&self, _scope: &str) -> Result<Option<ClaimRecord>, ClaimStoreError> {
        Err(ClaimStoreError::Io {
            path: "claim-authority".to_string(),
            message: "injected read failure".to_string(),
        })
    }

    fn claim(
        &self,
        _request: hodei_boards_core::ClaimRequest,
    ) -> Result<ClaimRecord, ClaimStoreError> {
        Err(ClaimStoreError::Io {
            path: "claim-authority".to_string(),
            message: "injected read failure".to_string(),
        })
    }

    fn scope_visibility(&self) -> &'static str {
        CLAIM_SCOPE_UNKNOWN
    }

    fn provider(&self) -> &'static str {
        PROVIDER_COMPATIBLE_FILE
    }
}

/// AC2: a read error is never «free». Through the selected failing
/// authority, explain and claim-next both error (never an eligible
/// report, never a claim), and the project's real file store stays
/// empty: no local exclusive reservation is invented as a fallback.
#[test]
fn read_error_is_never_free_and_writes_no_local_reservation() {
    let guard = TempGuard::new("read-error");
    let project = project(&guard.path);
    let task = task("HDB-1");
    let visible = [task.clone()];

    let explained = explain_task_with_authority(
        &project,
        &task,
        &visible,
        Some("alice"),
        1_000,
        &FailingAuthority,
    );
    assert!(
        matches!(explained, Err(ClaimStoreError::Io { .. })),
        "a failed read must error, never report free: {explained:?}"
    );

    let claimed = claim_next_with_authority(
        &project,
        &visible,
        "alice",
        3_600,
        1_000,
        8_192,
        &FailingAuthority,
    );
    assert!(
        matches!(claimed, Err(ClaimStoreError::Io { .. })),
        "claim-next must error on the failed own-scan read: {claimed:?}"
    );

    let local = FileClaimStore::for_project(&project);
    assert_eq!(
        local.current("HDB-1"),
        Ok(None),
        "no fallback local reservation may appear after an authority failure"
    );
}

/// AC2 (real file authority): a corrupt durable record is an IO
/// error on both paths — the incumbent fail-closed reading of the
/// file store, now reached only through the contract.
#[test]
fn corrupt_record_is_never_free() {
    let guard = TempGuard::new("corrupt-record");
    let project = project(&guard.path);
    let task = task("HDB-1");
    let visible = [task.clone()];
    let authority = FileClaimStore::new(project.backlog_path.clone());
    let authority: &dyn ClaimAuthority = &authority;

    claim_task_with_authority(authority, &task, "alice", 3_600, 1_000)
        .expect("seed a durable record");
    let locks = project.backlog_path.join(".locks");
    let mut records: Vec<PathBuf> = fs::read_dir(&locks)
        .expect("locks dir")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    assert_eq!(records.len(), 1, "exactly one claim record: {records:?}");
    fs::write(records.pop().expect("record path"), "not a claim record")
        .expect("corrupt the record");

    let explained =
        explain_task_with_authority(&project, &task, &visible, Some("bob"), 1_010, authority);
    assert!(
        matches!(explained, Err(ClaimStoreError::Io { .. })),
        "a corrupt record must error, never read as free: {explained:?}"
    );
    let claimed =
        claim_next_with_authority(&project, &visible, "bob", 3_600, 1_010, 8_192, authority);
    assert!(
        matches!(claimed, Err(ClaimStoreError::Io { .. })),
        "claim-next must error on the corrupt record: {claimed:?}"
    );
}

/// Journal store that never responds: the selected hosted
/// authority is down for every operation.
struct DownStore;

fn down<T>() -> Result<T, OpStoreError> {
    Err(OpStoreError::Backend(
        "journal authority not responding".to_string(),
    ))
}

#[async_trait]
impl OperationStore for DownStore {
    async fn prepare_and_enqueue_audit(
        &self,
        _request: PrepareOperation,
        _audit: Option<AuditOutboxEvent>,
    ) -> Result<OperationRecord, OpStoreError> {
        down()
    }

    async fn get(&self, _idempotency_key: &str) -> Result<Option<OperationRecord>, OpStoreError> {
        down()
    }

    async fn receipt(&self, _idempotency_key: &str) -> Result<Receipt, OpStoreError> {
        down()
    }

    async fn confirm_and_enqueue_audit(
        &self,
        _confirmation: ConfirmOperation,
        _audit: Option<AuditOutboxEvent>,
    ) -> Result<OperationRecord, OpStoreError> {
        down()
    }

    async fn fail(
        &self,
        _idempotency_key: &str,
        _writer_id: &str,
        _generation: i64,
        _reason: &str,
    ) -> Result<OperationRecord, OpStoreError> {
        down()
    }

    async fn mark_indeterminate(
        &self,
        _idempotency_key: &str,
        _writer_id: &str,
        _generation: i64,
        _reason: &str,
    ) -> Result<OperationRecord, OpStoreError> {
        down()
    }

    async fn reconcile(
        &self,
        _idempotency_key: &str,
        _observed: ObservedOutcome,
    ) -> Result<OperationRecord, OpStoreError> {
        down()
    }

    async fn acquire_writer(
        &self,
        _source_key: &str,
        _ref_name: &str,
        _writer_id: &str,
        _expected: Option<WriterLease>,
        _lease_expires_at_unix: i64,
    ) -> Result<WriterLease, OpStoreError> {
        down()
    }

    async fn release_writer(
        &self,
        _source_key: &str,
        _ref_name: &str,
        _writer_id: &str,
        _generation: i64,
        _released_at_unix: i64,
    ) -> Result<WriterLease, OpStoreError> {
        down()
    }

    async fn current_writer(
        &self,
        _source_key: &str,
        _ref_name: &str,
    ) -> Result<Option<WriterLease>, OpStoreError> {
        down()
    }

    async fn unresolved(
        &self,
        _source_key: &str,
        _ref_name: &str,
    ) -> Result<Vec<OperationRecord>, OpStoreError> {
        down()
    }

    async fn queued(
        &self,
        _idempotency_key: &str,
    ) -> Result<Option<QueuedOperation>, OpStoreError> {
        down()
    }

    async fn pending_queue(
        &self,
        _source_key: &str,
        _ref_name: &str,
    ) -> Result<Vec<QueuedOperation>, OpStoreError> {
        down()
    }

    async fn confirmed_head(
        &self,
        _source_key: &str,
        _ref_name: &str,
    ) -> Result<Option<String>, OpStoreError> {
        down()
    }

    async fn mark_published(
        &self,
        _idempotency_key: &str,
    ) -> Result<OperationRecord, OpStoreError> {
        down()
    }

    async fn record_operational_receipt(
        &self,
        _input: OperationalReceiptInput,
    ) -> Result<OperationalReceipt, OpStoreError> {
        down()
    }

    async fn operational_receipt(
        &self,
        _idempotency_key: &str,
    ) -> Result<Option<OperationalReceipt>, OpStoreError> {
        down()
    }

    async fn rebuild_projection(
        &self,
        _rebuild: RebuildProjection,
    ) -> Result<ProjectionHead, OpStoreError> {
        down()
    }

    async fn projection(
        &self,
        _source_key: &str,
        _ref_name: &str,
    ) -> Result<Option<ProjectionHead>, OpStoreError> {
        down()
    }

    async fn clear_projection(
        &self,
        _source_key: &str,
        _ref_name: &str,
    ) -> Result<(), OpStoreError> {
        down()
    }

    async fn enqueue_audit(
        &self,
        _event: AuditOutboxEvent,
    ) -> Result<AuditOutboxRecord, OpStoreError> {
        down()
    }

    async fn pending_audit(&self) -> Result<Vec<AuditOutboxRecord>, OpStoreError> {
        down()
    }

    async fn audit_event(
        &self,
        _event_id: &str,
    ) -> Result<Option<AuditOutboxRecord>, OpStoreError> {
        down()
    }

    async fn mark_audit_delivered(
        &self,
        _event_id: &str,
        _owner: &str,
    ) -> Result<AuditOutboxRecord, OpStoreError> {
        down()
    }
}

/// AC2 (hosted authority down): with the journal unreachable, the
/// hosted paths error fail-closed (`Storage`, never «free») and —
/// the point of the criterion — no local exclusive reservation is
/// minted as a degradation: the attached file store stays empty.
#[tokio::test]
async fn hosted_authority_down_never_degrades_to_local_reservation() {
    let guard = TempGuard::new("hosted-down");
    let project = project(&guard.path);
    let file_store = FileClaimStore::for_project(&project);
    let service =
        HostedClaimService::new(Arc::new(DownStore) as Arc<dyn OperationStore>, authorizer())
            .with_file_store(file_store.clone());
    let alice = context_for("alice").await;
    let task = task("HDB-1");
    let visible = [task.clone()];

    let current = service.current_record(&scope(), "HDB-1", 1_000).await;
    assert!(
        matches!(current, Err(HostedClaimError::Storage)),
        "down authority must error, never read as free: {current:?}"
    );
    let claimed = service
        .claim(&alice, &scope(), "HDB-1", 60, 1_000, None, None)
        .await;
    assert!(
        matches!(claimed, Err(HostedClaimError::Storage)),
        "down authority must refuse the claim: {claimed:?}"
    );
    let explained = service
        .explain_eligibility(&alice, &scope(), &task, &visible, &config(), 1_000, None)
        .await;
    assert!(
        matches!(explained, Err(HostedClaimError::Storage)),
        "down authority must refuse the explanation: {explained:?}"
    );

    assert_eq!(
        file_store.current("HDB-1"),
        Ok(None),
        "a down hosted authority never degrades to a local exclusive reservation"
    );
}
