//! Integration tests for HDB-257 (UXLAB-S25):
//! - AC1: Link a reference (external reference, project path, custody artifact),
//!        read it from dossier (Expediente), library (Biblioteca), and CLI `task view`.
//!        Removing the link preserves the original file on disk.
//!        Metadata listing never reads file bytes; deferred dossier omits attachment scan.
//! - AC2: Reject disallowed external/traversal/symlink paths, enforce authorization
//!        on open in the hosted profile, and never interpret untrusted HTML
//!        (`text/plain`, `nosniff`, sandbox CSP, `Content-Disposition: attachment`).

use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use hodei_authz::{
    AccountId, AuthenticationError, Credentials, PrincipalAuthenticator, PrincipalClaims,
    PrincipalId,
};
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::hosted::{HostedAuthorizer, HostedGate, PolicyBundleDraft, TrustedScope};
use hodei_boards::hosted_isolation::HostedLimits;
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards_backlog::project::ProjectContext;
use serde_json::Value;
use tower::ServiceExt;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_hodei-boards")
}

fn unique_dir(label: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb257-{label}-{}-{}",
        std::process::id(),
        id
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create temp dir");
    root
}

fn init_project(label: &str) -> PathBuf {
    let root = unique_dir(label);
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
        "backlog/assets",
        "backlog/attachments/TASK-1",
        "docs",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"RefsTest\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .expect("write config");
    root
}

fn run_cli(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(bin())
        .current_dir(root)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn run_json(root: &Path, args: &[&str]) -> Value {
    let out = run_cli(root, args);
    assert!(
        out.status.success(),
        "cli {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("parse cli json")
}

fn local_app(root: &Path) -> axum::Router {
    let project = ProjectContext::open(root).expect("load project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    local_router(state)
}

struct TestAuthenticator;

fn claims(account: &str, name: &str) -> PrincipalClaims {
    PrincipalClaims::new(
        PrincipalId::new(format!("hrn:hodei:iam:global:{account}:User/{name}")).expect("subject"),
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
            "tok-alice" => Ok(claims("acme", "alice")),
            "tok-bob" => Ok(claims("acme", "bob")),
            _ => Err(AuthenticationError::InvalidCredentials),
        }
    }
}

const POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
"#;

fn gated_app(root: &Path) -> axum::Router {
    let project = ProjectContext::open(root).expect("load project");
    let source = hodei_hrn::Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-main",
    )
    .expect("source hrn");
    let scope = TrustedScope::new("acme", None, source).expect("scope");
    let authorizer = Arc::new(HostedAuthorizer::new(
        PolicyBundleDraft::new("rev-1", None, POLICY)
            .publish()
            .expect("publish policy"),
    ));
    let gate = Arc::new(
        HostedGate::new(Arc::new(TestAuthenticator), authorizer, scope)
            .with_limits(HostedLimits::default())
            .with_audit_sink(Arc::new(InMemoryAuditSink::new())),
    );
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
        .with_hosted_gate(gate);
    local_router(state)
}

async fn call(
    app: axum::Router,
    uri: &str,
    token: Option<&str>,
) -> (StatusCode, HeaderMap, String) {
    let mut builder = Request::builder()
        .method("GET")
        .uri(uri)
        .header(header::HOST, "127.0.0.1");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).expect("body"))
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("bytes");
    (status, headers, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test]
async fn ac1_link_read_across_dossier_library_and_task_view_then_unlink_preserves_file() {
    let root = init_project("ac1");
    let project_file = root.join("docs/spec.txt");
    fs::write(&project_file, "ORIGINAL-SPEC-CONTENT").expect("write spec");
    let custody_file = root.join("backlog/attachments/TASK-1/evidence.txt");
    fs::write(&custody_file, "CUSTODY-BODY").expect("write attachment");

    let created = run_cli(
        &root,
        &["task", "create", "Reference lifecycle test", "--plain"],
    );
    assert!(
        created.status.success(),
        "task create failed: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let task_id = "TASK-1".to_string();

    // Link an external reference, a project path, and a custody artifact.
    let edit = run_cli(
        &root,
        &[
            "task",
            "edit",
            &task_id,
            "--add-ref",
            "https://example.com/spec",
            "--add-ref",
            "docs/spec.txt",
            "--add-ref",
            "backlog/attachments/TASK-1/evidence.txt",
        ],
    );
    assert!(
        edit.status.success(),
        "task edit failed: {}",
        String::from_utf8_lossy(&edit.stderr)
    );

    // 1. CLI `task view` shows all three references.
    let viewed = run_json(&root, &["task", "view", &task_id, "--json"]);
    let refs = viewed["task"]["references"]
        .as_array()
        .expect("references array");
    assert_eq!(refs.len(), 3, "viewed: {viewed}");

    let app = local_app(&root);

    // 2a. Deferred dossier does NOT scan attachments yet.
    let (status, _, body) = call(
        app.clone(),
        "/api/work/tasks/TASK-1/dossier?view=tabs&tab=detail",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let deferred_json: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(deferred_json["dossier"]["attachmentsLoaded"], false);
    assert!(deferred_json["dossier"]["referencesMetadata"].is_null());

    // 2b. Opening Expediente tab returns classified metadata distinguishing all 3 kinds.
    let (status, _, body) = call(
        app.clone(),
        "/api/work/tasks/TASK-1/dossier?view=tabs&tab=dossier",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let dossier_json: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(dossier_json["dossier"]["attachmentsLoaded"], true);
    let meta = dossier_json["dossier"]["referencesMetadata"]
        .as_array()
        .expect("referencesMetadata");
    assert_eq!(meta.len(), 3);
    assert_eq!(meta[0]["kind"], "reference");
    assert_eq!(meta[0]["allowed"], true);
    assert_eq!(meta[1]["kind"], "project_path");
    assert_eq!(meta[1]["allowed"], true);
    assert_eq!(meta[1]["exists"], true);
    assert_eq!(meta[1]["sizeBytes"], 21);
    assert_eq!(meta[2]["kind"], "custody_artifact");
    assert_eq!(meta[2]["allowed"], true);
    assert_eq!(meta[2]["sizeBytes"], 12);

    // 2c. Dedicated references endpoint agrees with Expediente.
    let (status, _, body) = call(app.clone(), "/api/work/tasks/TASK-1/references", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let refs_json: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(refs_json["references"].as_array().expect("refs").len(), 3);
    assert_eq!(refs_json["attachments"].as_array().expect("atts").len(), 1);
    assert_eq!(refs_json["attachments"][0]["name"], "evidence.txt");

    // 3. Biblioteca (`GET /api/work/library`) includes the task references.
    let (status, _, body) = call(app.clone(), "/api/work/library", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let lib_json: Value = serde_json::from_str(&body).expect("json");
    let task_refs = lib_json["taskReferences"]
        .as_array()
        .expect("taskReferences");
    assert_eq!(task_refs.len(), 1);
    assert_eq!(task_refs[0]["taskId"], "TASK-1");
    assert_eq!(task_refs[0]["references"].as_array().expect("refs").len(), 3);

    // Remove the project path link; the original file MUST remain intact on disk.
    let unlink = run_cli(
        &root,
        &["task", "edit", &task_id, "--remove-ref", "docs/spec.txt"],
    );
    assert!(
        unlink.status.success(),
        "unlink failed: {}",
        String::from_utf8_lossy(&unlink.stderr)
    );
    assert_eq!(
        fs::read_to_string(&project_file).expect("spec still exists"),
        "ORIGINAL-SPEC-CONTENT"
    );
    let after = run_json(&root, &["task", "view", &task_id, "--json"]);
    assert_eq!(
        after["task"]["references"]
            .as_array()
            .expect("refs")
            .len(),
        2
    );

    let (status, _, body) = call(app, "/api/work/library", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let lib_after: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(
        lib_after["taskReferences"][0]["references"]
            .as_array()
            .expect("refs")
            .len(),
        2
    );

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_rejects_external_paths_enforces_auth_on_open_and_hardens_untrusted_html() {
    let root = init_project("ac2");
    let outside = unique_dir("ac2-outside");
    let secret_file = outside.join("secret.txt");
    fs::write(&secret_file, "OUTSIDE-SECRET-MARKER").expect("write secret");

    fs::write(
        root.join("backlog/assets/evil.html"),
        "<script>alert(1)</script>",
    )
    .expect("write evil html asset");
    fs::write(
        root.join("backlog/attachments/TASK-1/report.html"),
        "<script>alert('xss')</script>",
    )
    .expect("write html attachment");
    std::os::unix::fs::symlink(&secret_file, root.join("backlog/assets/escape.txt"))
        .expect("asset symlink");
    std::os::unix::fs::symlink(
        &secret_file,
        root.join("backlog/attachments/TASK-1/escape.txt"),
    )
    .expect("attachment symlink");

    let created = run_cli(&root, &["task", "create", "Security test", "--plain"]);
    assert!(
        created.status.success(),
        "task create failed: {}",
        String::from_utf8_lossy(&created.stderr)
    );
    let task_id = "TASK-1".to_string();
    let edit = run_cli(
        &root,
        &[
            "task",
            "edit",
            &task_id,
            "--add-ref",
            "../outside/secret.txt",
            "--add-ref",
            "/etc/passwd",
            "--add-ref",
            "file:///etc/passwd",
            "--add-ref",
            "javascript:alert(1)",
            "--add-ref",
            "backlog/assets/escape.txt",
            "--add-ref",
            "backlog/attachments/TASK-1/escape.txt",
        ],
    );
    assert!(edit.status.success());

    // Local profile: metadata flags every unsafe reference as disallowed.
    let local = local_app(&root);
    let (status, _, body) = call(local.clone(), "/api/work/tasks/TASK-1/references", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let meta: Value = serde_json::from_str(&body).expect("json");
    for entry in meta["references"].as_array().expect("refs") {
        assert_eq!(entry["allowed"], false, "expected disallowed: {entry}");
        assert!(entry["openUrl"].is_null(), "must not emit openUrl: {entry}");
    }

    // Escaping symlinks are rejected with 404 even in local mode.
    for path in [
        "/assets/escape.txt",
        "/api/work/tasks/TASK-1/attachments/escape.txt",
        "/api/work/tasks/TASK-1/attachments/..%2F..%2Fconfig.yml",
    ] {
        let (status, _, body) = call(local.clone(), path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path} -> {body}");
        assert!(!body.contains("OUTSIDE-SECRET-MARKER"), "{path} leaked");
    }

    // Untrusted HTML is served as text/plain with nosniff, sandbox CSP, and attachment disposition.
    for html_path in [
        "/assets/evil.html",
        "/api/work/tasks/TASK-1/attachments/report.html",
    ] {
        let (status, headers, body) = call(local.clone(), html_path, None).await;
        assert_eq!(status, StatusCode::OK, "{html_path} -> {body}");
        let ct = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert_eq!(ct, "text/plain; charset=utf-8", "{html_path} ct={ct}");
        assert_eq!(
            headers
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .and_then(|v| v.to_str().ok()),
            Some("nosniff"),
            "{html_path}"
        );
        let csp = headers
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        assert!(
            csp.contains("sandbox") && csp.contains("default-src 'none'"),
            "{html_path} csp={csp}"
        );
        assert_eq!(
            headers
                .get(header::CONTENT_DISPOSITION)
                .and_then(|v| v.to_str().ok()),
            Some("attachment"),
            "{html_path}"
        );
    }

    // Hosted profile: authorization is enforced on listing and opening.
    let gated = gated_app(&root);

    // Authorized principal (alice) can list references, see TASK-1 in library, and open attachment.
    let (status, _, body) = call(
        gated.clone(),
        "/api/work/tasks/TASK-1/references",
        Some("tok-alice"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "alice refs: {body}");
    let (status, _, body) = call(gated.clone(), "/api/work/library", Some("tok-alice")).await;
    assert_eq!(status, StatusCode::OK, "alice library: {body}");
    let alice_lib: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(
        alice_lib["taskReferences"].as_array().expect("refs").len(),
        1
    );
    let (status, _, _) = call(
        gated.clone(),
        "/api/work/tasks/TASK-1/attachments/report.html",
        Some("tok-alice"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Unauthorized principal (bob) gets uniform 404 on references and open, and empty library taskReferences.
    let (status, _, _) = call(
        gated.clone(),
        "/api/work/tasks/TASK-1/references",
        Some("tok-bob"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, body) = call(
        gated.clone(),
        "/api/work/tasks/TASK-1/attachments/report.html",
        Some("tok-bob"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!body.contains("alert"), "bob must not see attachment body");
    let (status, _, body) = call(gated, "/api/work/library", Some("tok-bob")).await;
    assert_eq!(status, StatusCode::OK, "bob library: {body}");
    let bob_lib: Value = serde_json::from_str(&body).expect("json");
    assert!(
        bob_lib["taskReferences"]
            .as_array()
            .expect("refs")
            .is_empty(),
        "bob must not see withheld task references: {bob_lib}"
    );

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&outside);
}
