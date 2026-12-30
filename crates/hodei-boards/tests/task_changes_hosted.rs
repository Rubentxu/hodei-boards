//! HDB-34 (AG-04) hosted-profile integration: change-proposal preview
//! and apply bind the token to tenant, actor and source scope, revalidate
//! the current hosted claim, fail closed without a composed claim service,
//! refuse previews without write authority (a preview grants no
//! permission) and confine the proposal sidecar inside the project root.

use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::hosted::{HostedAuthorizer, HostedGate, PolicyBundleDraft, TrustedScope};
use hodei_boards::hosted_claims::HostedClaimService;
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards_backlog::claims::now_unix;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::{BASELINE_BATCH_CONTRACT, CHANGE_CAPABILITY};
use hodei_boards_store::{OperationStore, SqliteOperationStore};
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
            "ingest" => Ok(claims_for("acme", "ServiceAccount", "ingest")),
            "carol" => Ok(claims_for("other", "User", "carol")),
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
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::ServiceAccount::"hrn:hodei:iam:global:acme:ServiceAccount/ingest", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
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
    let bundle = PolicyBundleDraft::new("rev1", None, POLICY)
        .publish()
        .expect("valid bundle");
    Arc::new(HostedAuthorizer::new(bundle))
}

fn scratch_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let root =
        std::env::temp_dir().join(format!("hdb34-hosted-{tag}-{}-{nanos}", std::process::id()));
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
        "project_name: \"Hosted Change Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .expect("config");
    fs::write(
        root.join("backlog/tasks/task-1 - Alpha.md"),
        "---\nid: TASK-1\ntitle: Alpha\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nAlpha body.\n",
    )
    .expect("task 1");
    root
}

fn task_text(root: &Path) -> String {
    let mut names: Vec<PathBuf> = fs::read_dir(root.join("backlog/tasks"))
        .expect("tasks dir")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("task-1"))
        })
        .collect();
    names.sort();
    let path = names.first().expect("task 1 file").clone();
    fs::read_to_string(path).expect("task text")
}

async fn gated_call(
    app: &axum::Router,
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
        .clone()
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

fn preview_body() -> Value {
    json!({
        "items": [
            { "taskId": "TASK-1", "edit": { "title": "Hosted Renamed" } }
        ]
    })
}

#[tokio::test]
async fn hosted_change_proposals_bind_tenant_actor_scope_and_revalidate_claim() {
    let root = scratch_project("bind");
    let before = task_text(&root);
    let gate_authorizer = authorizer();

    // Without a composed claim service the change routes fail closed:
    // no file-claim fallback.
    let bare_gate = Arc::new(HostedGate::new(
        Arc::new(TestAuthenticator),
        gate_authorizer.clone(),
        scope(),
    ));
    let project = ProjectContext::open(&root).expect("project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
        .with_hosted_gate(bare_gate);
    let bare_app = local_router(state);
    let (status, unavailable) = gated_call(
        &bare_app,
        "POST",
        "/api/tasks/changes/preview",
        "alice",
        Some(preview_body()),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{unavailable}");
    let (status, unavailable_apply) = gated_call(
        &bare_app,
        "POST",
        "/api/tasks/changes/apply",
        "alice",
        Some(json!({ "token": "hdbprev1-missing" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{unavailable_apply}"
    );
    assert_eq!(
        task_text(&root),
        before,
        "failed preview must write nothing"
    );

    // Journal-backed claim service composed for the same scope.
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let claims = Arc::new(HostedClaimService::new(store, gate_authorizer.clone()));
    let gate = Arc::new(
        HostedGate::new(Arc::new(TestAuthenticator), gate_authorizer, scope())
            .with_claims(Arc::clone(&claims)),
    );
    let project = ProjectContext::open(&root).expect("project again");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
        .with_hosted_gate(gate);
    let app = local_router(state);

    // A preview is authorized like a write: a read-only principal gets
    // no preview and therefore no permission from previewing.
    let (status, denied) = gated_call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        "ingest",
        Some(preview_body()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{denied}");

    // Preview without a claim captures the unclaimed snapshot.
    let (status, preview1) = gated_call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        "alice",
        Some(preview_body()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview1}");
    assert_eq!(preview1["capability"], json!(CHANGE_CAPABILITY));
    assert_eq!(
        preview1["baselineBatchContract"],
        json!(BASELINE_BATCH_CONTRACT)
    );
    assert_eq!(preview1["binding"]["tenant"], json!("acme"));
    assert_eq!(
        preview1["binding"]["actor"],
        json!("hrn:hodei:iam:global:acme:User/alice")
    );
    assert_eq!(
        preview1["binding"]["scope"],
        json!(source_hrn().canonical())
    );
    assert_eq!(preview1["items"][0]["claim"]["wasActive"], json!(false));
    let token1 = preview1["token"].as_str().expect("token1").to_string();
    assert!(token1.starts_with("hdbprev1-"), "{token1}");
    assert_eq!(task_text(&root), before, "preview must not write");

    // The same token cannot cross tenants or actors: bob is authorized
    // for the same task but is a different actor; carol is unauthorized.
    let (status, stolen_view) = gated_call(
        &app,
        "GET",
        &format!("/api/tasks/changes/{token1}"),
        "bob",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{stolen_view}");
    assert_eq!(stolen_view["code"], json!("PREVIEW_TOKEN_NOT_TRANSFERABLE"));
    let (status, stolen_apply) = gated_call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        "bob",
        Some(json!({ "token": token1, "batchId": "hosted-stolen" })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{stolen_apply}");
    assert_eq!(
        stolen_apply["code"],
        json!("PREVIEW_TOKEN_NOT_TRANSFERABLE")
    );
    let (status, foreign_tenant) = gated_call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        "carol",
        Some(json!({ "token": token1, "batchId": "hosted-foreign" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{foreign_tenant}");
    assert_eq!(task_text(&root), before, "stolen tokens must not apply");

    // A hosted claim that appears after preview invalidates the snapshot.
    let alice = context_for("alice").await;
    let claim = claims
        .claim(&alice, &scope(), "TASK-1", 3_600, now_unix(), None, None)
        .await
        .expect("alice claims TASK-1");
    assert_eq!(claim.generation, 1);
    let (status, claim_view) = gated_call(
        &app,
        "GET",
        &format!("/api/tasks/changes/{token1}"),
        "alice",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{claim_view}");
    assert_eq!(claim_view["code"], json!("CLAIM_CHANGED"));
    let (status, claim_apply) = gated_call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        "alice",
        Some(json!({ "token": token1, "batchId": "hosted-claim" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claim_apply}");
    assert_eq!(claim_apply["receipt"]["confirmed"], json!(0));
    assert_eq!(claim_apply["receipt"]["rejected"], json!(1));
    assert_eq!(
        claim_apply["receipt"]["items"][0]["code"],
        json!("CLAIM_CHANGED")
    );
    assert_eq!(task_text(&root), before, "rejected claim must not write");

    // Previewing while holding the hosted claim binds its snapshot and
    // apply succeeds with a per-item receipt.
    let (status, preview2) = gated_call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        "alice",
        Some(preview_body()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview2}");
    assert_eq!(preview2["items"][0]["claim"]["wasActive"], json!(true));
    assert_eq!(preview2["items"][0]["claim"]["generation"], json!(1));
    assert_eq!(
        preview2["items"][0]["claim"]["holderSubject"],
        json!("hrn:hodei:iam:global:acme:User/alice")
    );
    let token2 = preview2["token"].as_str().expect("token2").to_string();
    assert_ne!(token2, token1);
    let (status, applied) = gated_call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        "alice",
        Some(json!({ "token": token2, "batchId": "hosted-ok" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["receipt"]["confirmed"], json!(1), "{applied}");
    let entry = &applied["receipt"]["items"][0];
    assert_eq!(entry["state"], json!("confirmed"));
    assert!(entry["receiptId"]
        .as_str()
        .expect("receipt id")
        .starts_with("rcpt-"));
    assert_eq!(entry["resultingRevision"].as_str().map(str::len), Some(64));
    assert!(task_text(&root).contains("title: Hosted Renamed"));

    let _ = fs::remove_dir_all(&root);
}

/// HDB-328 corrector (F5): the new bandeja endpoints under a
/// hosted gate. The list returns only proposals whose tasks are
/// visible to the verified principal (no foreign task ids or
/// tokens leak), and taking another actor's proposal into review
/// receives the real hosted denial (403
/// `PREVIEW_TOKEN_NOT_TRANSFERABLE`, the strict HDB-34 binding)
/// without mutating the sidecar (SHA-256 before/after).
#[tokio::test]
async fn hosted_bandeja_list_filters_by_visibility_and_take_denied_without_mutation() {
    fn sha(bytes: &[u8]) -> String {
        hodei_boards_backlog::locks::sha256_hex(bytes)
    }
    fn sidecar_hashes(root: &Path) -> Vec<(String, String)> {
        let dir = root.join("backlog/.proposals/previews");
        let mut out: Vec<(String, String)> = fs::read_dir(&dir)
            .expect("previews dir")
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .map(|path| {
                let name = path
                    .file_name()
                    .expect("preview file name")
                    .to_string_lossy()
                    .into_owned();
                (name, sha(&fs::read(&path).expect("preview bytes")))
            })
            .collect();
        out.sort();
        out
    }

    let root = scratch_project("bandeja");
    fs::write(
        root.join("backlog/tasks/task-2 - Beta.md"),
        "---\nid: TASK-2\ntitle: Beta\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBeta body.\n",
    )
    .expect("task 2");
    // Alice may read/write TASK-1 and TASK-2; bob only TASK-1
    // (the shared POLICY grants bob TASK-1 alone).
    let policy = format!(
        "{POLICY}permit(principal == Iam::User::\"hrn:hodei:iam:global:acme:User/alice\", action == Boards::Action::\"ReadWorkItem\", resource == Boards::WorkItem::\"hrn:hodei:boards:global:acme:WorkItem/TASK-2\");\npermit(principal == Iam::User::\"hrn:hodei:iam:global:acme:User/alice\", action == Boards::Action::\"WriteWorkItem\", resource == Boards::WorkItem::\"hrn:hodei:boards:global:acme:WorkItem/TASK-2\");\n"
    );
    let bundle = PolicyBundleDraft::new("rev-bandeja", None, &policy)
        .publish()
        .expect("valid bundle");
    let gate_authorizer = Arc::new(HostedAuthorizer::new(bundle));
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let claims = Arc::new(HostedClaimService::new(store, gate_authorizer.clone()));
    let gate = Arc::new(
        HostedGate::new(Arc::new(TestAuthenticator), gate_authorizer, scope())
            .with_claims(claims),
    );
    let project = ProjectContext::open(&root).expect("project");
    let state =
        LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1])).with_hosted_gate(gate);
    let app = local_router(state);

    // Alice proposes one change per task.
    let (status, preview1) = gated_call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        "alice",
        Some(preview_body()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview1}");
    let token1 = preview1["token"].as_str().expect("token1").to_string();
    let (status, preview2) = gated_call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        "alice",
        Some(json!({
            "items": [
                { "taskId": "TASK-2", "edit": { "title": "Hosted Beta Renamed" } }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview2}");
    let token2 = preview2["token"].as_str().expect("token2").to_string();
    assert_ne!(token1, token2);

    let task1_before = task_text(&root);
    let sidecar_before = sidecar_hashes(&root);
    assert_eq!(sidecar_before.len(), 2, "{sidecar_before:?}");

    // Bob's bandeja list: only the TASK-1 proposal (visible to
    // him); the TASK-2 proposal, its token and its task id do
    // not leak anywhere in the response.
    let (status, list) = gated_call(&app, "GET", "/api/tasks/changes", "bob", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let proposals = list["proposals"].as_array().expect("proposals");
    assert_eq!(proposals.len(), 1, "{list}");
    assert_eq!(proposals[0]["token"], json!(token1));
    assert_eq!(proposals[0]["items"][0]["taskId"], json!("TASK-1"));
    let list_text = list.to_string();
    assert!(!list_text.contains(&token2), "foreign token leaked: {list}");
    assert!(!list_text.contains("TASK-2"), "foreign task id leaked: {list}");

    // Alice's list still carries both proposals.
    let (status, alice_list) =
        gated_call(&app, "GET", "/api/tasks/changes", "alice", None).await;
    assert_eq!(status, StatusCode::OK, "{alice_list}");
    assert_eq!(
        alice_list["proposals"].as_array().expect("proposals").len(),
        2,
        "{alice_list}"
    );

    // Bob taking alice's proposal into review in the hosted
    // profile receives the real denial and nothing mutates.
    let (status, denied) = gated_call(
        &app,
        "POST",
        &format!("/api/tasks/changes/{token1}/take-review"),
        "bob",
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["code"], json!("PREVIEW_TOKEN_NOT_TRANSFERABLE"));
    let (status, denied2) = gated_call(
        &app,
        "POST",
        &format!("/api/tasks/changes/{token2}/take-review"),
        "bob",
        Some(json!({})),
    )
    .await;
    assert_ne!(status, StatusCode::OK, "{denied2}");
    assert_eq!(sidecar_hashes(&root), sidecar_before);
    assert_eq!(task_text(&root), task1_before);

    // The original proposal still resolves for its proposer.
    let (status, review) = gated_call(
        &app,
        "GET",
        &format!("/api/tasks/changes/{token1}/review"),
        "alice",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{review}");
    assert_eq!(review["state"], json!("pending"));
    assert_eq!(review["proposerActor"], json!("hrn:hodei:iam:global:acme:User/alice"));

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn hosted_change_proposals_confine_the_sidecar_to_the_project_root() {
    let root = scratch_project("confine");
    let outside = std::env::temp_dir().join(format!(
        "hdb34-hosted-outside-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    fs::create_dir_all(&outside).expect("outside dir");
    std::os::unix::fs::symlink(&outside, root.join("backlog/.proposals")).expect("plant symlink");

    let gate_authorizer = authorizer();
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let claims = Arc::new(HostedClaimService::new(store, gate_authorizer.clone()));
    let gate = Arc::new(
        HostedGate::new(Arc::new(TestAuthenticator), gate_authorizer, scope()).with_claims(claims),
    );
    let project = ProjectContext::open(&root).expect("project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
        .with_hosted_gate(gate);
    let app = local_router(state);

    let (status, refused) = gated_call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        "alice",
        Some(preview_body()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{refused}");
    assert_eq!(
        fs::read_dir(&outside).expect("outside listing").count(),
        0,
        "escaped sidecar must receive no writes"
    );
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&outside);
}
