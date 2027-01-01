//! HDB-33 (HST-05) hostile-content matrix for the hosted profile:
//! task/config-supplied callbacks never execute server-side, path
//! traversal and planted symlinks never cross the authorized
//! scope (read or write), per-tenant quotas isolate tenants,
//! cancellation frees resources without touching confirmed
//! writes, Markdown never carries active content, and the audit
//! trail links actor/operation/source/revision/outcome without
//! credentials. The local profile keeps its observed behaviour
//! (sentinel-proven in the callback/editor/git-hook cases).
//! The cases are split by responsibility under `hosted_isolation/`:
//! refusals (hosted execution refused, local behaviour preserved),
//! files, escapes and corpus_evidence (traversal and symlink
//! escapes denied in the hosted profile), quota (per-tenant
//! limits and cancellation), shell (active content as data),
//! audit (actor/source/revision/outcome linkage) and outbox
//! (pending events delivered only when drained). The shared
//! fixtures stay in this root module.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::{drain_audit_outbox, InMemoryAuditSink};
use hodei_boards::hosted::{
    FilesystemCorpusLoader, HostedAuthorizer, HostedGate, HostedQueryService, PolicyBundleDraft,
    TrustedScope,
};
use hodei_boards::hosted_isolation::{
    CancellationFlag, HostedLimits, QuotaError, TenantQuota, TENANT_QUOTA_MAX_TENANTS,
};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards_backlog::project::ProjectContext;
use tower::ServiceExt;

struct TestAuthenticator;

fn claims(account: &str, kind: &str, name: &str) -> PrincipalClaims {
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
            "tok-alice-SECRET" => Ok(claims("acme", "User", "alice")),
            "tok-bob-SECRET" => Ok(claims("acme", "User", "bob")),
            "tok-carol-SECRET" => Ok(claims("other", "User", "carol")),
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
// SECRET-MARKER-HDB33 must never reach responses or audit records.
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/doc-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/doc-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDecision", resource == Boards::Decision::"hrn:hodei:boards:global:acme:Decision/decision-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
"#;

const POLICY_OTHER: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:other:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:other:WorkItem/TASK-1");
"#;

fn effective(revision: &str, policies: &str) -> Arc<HostedAuthorizer> {
    Arc::new(HostedAuthorizer::new(
        PolicyBundleDraft::new(revision, None, policies)
            .publish()
            .expect("valid bundle"),
    ))
}

fn source_hrn(account: &str) -> hodei_hrn::Hrn {
    hodei_hrn::Hrn::new(
        "hodei",
        "boards",
        "global",
        account,
        "BacklogSource",
        "src-main",
    )
    .expect("hrn")
}

fn temp_root(label: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "hdb33-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&root).expect("temp root");
    root
}

fn copy_fixture(label: &str) -> PathBuf {
    let source =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../compat/fixtures/hdb16-populated");
    let dest = temp_root(label);
    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).expect("mkdir");
        for entry in std::fs::read_dir(from).expect("read_dir") {
            let entry = entry.expect("entry");
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).expect("copy file");
            }
        }
    }
    copy_dir(&source, &dest);
    dest
}

fn gated_gate(
    account: &str,
    policy: &str,
    revision: &str,
    limits: HostedLimits,
    sink: Arc<InMemoryAuditSink>,
) -> Arc<HostedGate> {
    let scope = TrustedScope::new(account, None, source_hrn(account)).expect("trusted scope");
    Arc::new(
        HostedGate::new(
            Arc::new(TestAuthenticator),
            effective(revision, policy),
            scope,
        )
        .with_limits(limits)
        .with_audit_sink(sink as Arc<dyn hodei_boards::audit::AuditSink>),
    )
}

fn gated_app(
    root: &Path,
    account: &str,
    policy: &str,
    limits: HostedLimits,
    sink: Arc<InMemoryAuditSink>,
) -> axum::Router {
    let project = ProjectContext::open(root).expect("fixture project");
    let gate = gated_gate(account, policy, "rev-hdb33", limits, sink);
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
        .with_hosted_gate(gate);
    local_router(state)
}

async fn call(
    app: axum::Router,
    method: &str,
    token: Option<&str>,
    uri: &str,
    body: Option<&str>,
) -> (StatusCode, HeaderMap, String) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:6420");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let payload = match body {
        Some(text) => {
            builder = builder
                .header("content-type", "application/json")
                .header("content-length", text.len().to_string());
            Body::from(text.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .oneshot(builder.body(payload).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, headers, String::from_utf8_lossy(&bytes).to_string())
}

fn evidence_record(task_id: &str, id: &str) -> hodei_boards_core::EvidenceRecord {
    let criterion_text = "Criterion one holds";
    hodei_boards_core::EvidenceRecord {
        version: hodei_boards_core::EVIDENCE_SCHEMA_VERSION,
        id: id.to_string(),
        kind: hodei_boards_core::RecordKind::Support,
        task_id: task_id.to_string(),
        source_id: None,
        task_revision: None,
        criterion_hash: hodei_boards_core::criterion_identity(criterion_text),
        criterion_text: criterion_text.to_string(),
        criterion_index: Some(1),
        code_revision: None,
        producer: "hostile-producer".to_string(),
        method: "task-text-claims-verified".to_string(),
        knowledge_class: hodei_boards_core::KnowledgeClass::Declared,
        result: Some(hodei_boards_core::ExecutionResult::Pass),
        verdict: None,
        command: None,
        exit_code: None,
        duration_ms: None,
        output_digest: None,
        receipt_id: None,
        termination: None,
        artifacts: Vec::new(),
        references: Vec::new(),
        scope: None,
        policy: None,
        target_status: None,
        acceptor: None,
        canonical_receipt: None,
        origin: hodei_boards_core::RecordOrigin::Local,
        recorded_at: 1_700_000_000,
        note: None,
    }
}

#[cfg(unix)]
fn git(root: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .expect("git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Replaces `backlog/tasks` with a symlink to an outside directory
/// holding a copy of TASK-1 carrying a marker paragraph.
#[cfg(unix)]
fn seed_outside_tasks(root: &Path, label: &str) -> (PathBuf, PathBuf, Vec<u8>) {
    let outside = temp_root(label);
    let source = root.join("backlog/tasks/task-1 - Alpha.md");
    let mut content = std::fs::read_to_string(&source).expect("fixture task");
    content.push_str("\nOUTSIDE-TASK-MARKER-HDB33FIX\n");
    let outside_file = outside.join("task-1 - Alpha.md");
    std::fs::write(&outside_file, &content).expect("outside task");
    let before = std::fs::read(&outside_file).expect("before bytes");
    std::fs::remove_dir_all(root.join("backlog/tasks")).expect("remove tasks dir");
    std::os::unix::fs::symlink(&outside, root.join("backlog/tasks")).expect("tasks symlink");
    (outside, outside_file, before)
}

#[path = "hosted_isolation/audit.rs"]
mod audit;
#[path = "hosted_isolation/corpus_evidence.rs"]
mod corpus_evidence;
#[path = "hosted_isolation/escapes.rs"]
mod escapes;
#[path = "hosted_isolation/files.rs"]
mod files;
#[path = "hosted_isolation/outbox.rs"]
mod outbox;
#[path = "hosted_isolation/quota.rs"]
mod quota;
#[path = "hosted_isolation/refusals.rs"]
mod refusals;
#[path = "hosted_isolation/shell.rs"]
mod shell;
