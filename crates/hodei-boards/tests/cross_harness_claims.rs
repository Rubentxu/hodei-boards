//! HDB-45 (A03) cross-harness claim journeys: two incompatible
//! writers (separate CLI processes, separate store instances over
//! the same on-disk backlog, and two hosted claim services over the
//! same operation journal) contend over the same scope.
//!
//! The single-writer journeys live in `claims.rs` /
//! `hosted_claims.rs` (HDB-29); this suite only adds the adoption
//! crossing the protocols of the delegated/supervised task loops
//! require:
//! - AC1: simultaneous incompatible writers never both hold a claim.
//! - AC2: a superseded generation never confirms a mutation, even
//!   when the confirmation is asked through the stale harness.
//! - AC3: a timeout (claim mutex) or an expired/unknown lease never
//!   frees a scope whose holder or unresolved operation is alive.
//! - AC4: recovery by the same principal adopts the live claim and
//!   the prepared operation as-is, without a new generation and
//!   without duplicating effects.
//!
//! The cases are split by responsibility under `cross_harness_claims/`:
//! local (compatible-file harness journeys), hosted (in-process
//! hosted-instance journeys) and processes (real-process races: the
//! CLI subprocess crossing and the self-spawned hosted helper).
//! The shared fixtures stay in this root module.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::hosted::{HostedAuthorizer, PolicyBundleDraft, TrustedScope};
use hodei_boards::hosted_claims::{claim_principal, HostedClaimError, HostedClaimService};
use hodei_boards_backlog::claims::{file_revision, ClaimStoreError, FileClaimStore};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::mutate::{edit_task, EditTaskInput};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::{
    ClaimError, ClaimRequest, ClaimToken, VerifiedPrincipal, PRINCIPAL_LOCAL,
    PROVIDER_COMPATIBLE_FILE, PROVIDER_HOSTED_SQL,
};
use hodei_boards_store::{
    ConfirmOperation, ObservedOutcome, OpStoreError, OperationState, OperationStore,
    PrepareOperation, SourceProfile, SqliteOperationStore,
};
use hodei_hrn::Hrn;
use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb45-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Cross Harness Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, status: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let path = root.join(format!("backlog/tasks/{slug} - Title {id}.md"));
    let content = format!(
        "---\nid: {id}\ntitle: Title {id}\nstatus: {status}\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n"
    );
    fs::write(&path, content).expect("write task");
    path
}

fn run_cli(project: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .env("TMPDIR", std::env::var("TMPDIR").unwrap_or_default())
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn local_principal(subject: &str) -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: subject.to_string(),
        kind: PRINCIPAL_LOCAL.to_string(),
        account: None,
    }
}

fn claim_request(
    subject: &str,
    ttl_secs: i64,
    now_unix: i64,
    revision: Option<String>,
) -> ClaimRequest {
    ClaimRequest {
        scope: "TASK-1".to_string(),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        principal: local_principal(subject),
        lease_ttl_secs: ttl_secs,
        now_unix,
        observed_revision: revision,
        delegation: None,
        delegator_may: false,
    }
}

fn edit_description(project: &ProjectContext, description: &str) {
    let mut input = EditTaskInput::default();
    input.description = Some(description.to_string());
    edit_task(project, "TASK-1", input).expect("edit applies");
}

// --- Hosted helpers (same shapes as tests/hosted_claims.rs) ---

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

fn authorizer() -> Arc<HostedAuthorizer> {
    Arc::new(HostedAuthorizer::new(
        PolicyBundleDraft::new("rev1", None, POLICY)
            .publish()
            .expect("valid bundle"),
    ))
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

fn claim_ref(task_id: &str) -> String {
    format!("claim:{}", sha256_hex(task_id.as_bytes()))
}

fn prepare(
    task_id: &str,
    key: &str,
    writer: &str,
    generation: i64,
    payload: &[u8],
) -> PrepareOperation {
    PrepareOperation {
        idempotency_key: key.to_string(),
        source_key: source_hrn().canonical(),
        ref_name: claim_ref(task_id),
        payload: payload.to_vec(),
        profile: SourceProfile::ServiceManaged,
        expected_old_ref_value: None,
        writer_id: writer.to_string(),
        generation,
    }
}

fn hosted_service(store: Arc<dyn OperationStore>) -> Arc<HostedClaimService> {
    Arc::new(HostedClaimService::new(store, authorizer()))
}

#[path = "cross_harness_claims/hosted.rs"]
mod hosted;
#[path = "cross_harness_claims/local.rs"]
mod local;
#[path = "cross_harness_claims/processes.rs"]
mod processes;
