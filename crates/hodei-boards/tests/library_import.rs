//! Focal contract for the library import endpoint
//! `POST /api/work/library/import` (HDB-321 / R9-12):
//!
//! - Local profile keeps the travelled contract: a repeated
//!   managed title without an explicit destination answers 409
//!   with the existing identity, `destination=replace` with the
//!   wrong `replaceId` answers 409, an explicit create answers
//!   201, a correct replace answers 200, and an empty title or a
//!   replace without `replaceId` answers 400 — refusals write
//!   nothing.
//! - Gated (hosted) profile: a principal without per-record write
//!   permission on the duplicate never receives the 409 identity
//!   (an existence/title oracle); every duplicate answer is the
//!   uniform 404 of `put_document`, with no write. A principal
//!   with write permission keeps the local 409/200 behaviour.
//! - The store keeps the submitted string bytes verbatim (CRLF
//!   line endings and a leading U+FEFF included) for explicit
//!   creates; the managed envelope only adds frontmatter and the
//!   declared trailing newline.

use std::collections::BTreeMap;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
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
use hodei_boards_backlog::{DocumentCreateInput, DocumentStore};
use serde_json::Value;
use tower::ServiceExt;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const TITLE: &str = "Guía de revisión de cambios";
const ORIGINAL_BODY: &str = "# Original\n";

fn unique_dir(label: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb321-{label}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).expect("create temp dir");
    root
}

fn init_project(label: &str) -> PathBuf {
    let root = unique_dir(label);
    for dir in ["backlog/tasks", "backlog/docs", "backlog/decisions"] {
        fs::create_dir_all(root.join(dir)).expect("create dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"ImportTest\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .expect("write config");
    root
}

/// Seeds one managed document (`doc-1`) through the store itself.
fn seed_document(root: &Path) -> String {
    let project = ProjectContext::open(root).expect("load project");
    let store = DocumentStore::from_project(&project);
    let document = store
        .create_document(DocumentCreateInput {
            title: TITLE.to_string(),
            content: Some(ORIGINAL_BODY.to_string()),
            doc_type: Some("guide".to_string()),
            path: None,
            tags: None,
        })
        .expect("seed document");
    assert_eq!(document.id, "doc-1");
    document.id
}

fn seed_file_bytes(root: &Path) -> Vec<u8> {
    let project = ProjectContext::open(root).expect("load project");
    let store = DocumentStore::from_project(&project);
    let document = store
        .list_documents()
        .expect("list documents")
        .into_iter()
        .find(|document| document.id == "doc-1")
        .expect("doc-1 must exist");
    fs::read(store.file_path(&document)).expect("read seed file")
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

/// Alice may write `doc-1`; bob passes the route-level source
/// gate (ReadSource + WriteSource) but holds no document write
/// permit, so only the per-record gate stands between him and
/// the duplicate identity.
const POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/doc-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/doc-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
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

async fn call_import(
    app: axum::Router,
    body: Value,
    token: Option<&str>,
) -> (StatusCode, HeaderMap, String) {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/api/work/library/import")
        .header(header::HOST, "127.0.0.1")
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = app
        .oneshot(
            builder
                .body(Body::from(body.to_string()))
                .expect("body"),
        )
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("bytes");
    (status, headers, String::from_utf8_lossy(&bytes).to_string())
}

fn json_body(body: &str) -> Value {
    serde_json::from_str(body).expect("json response")
}

#[tokio::test]
async fn local_contract_stays_409_201_200_400_and_refusals_write_nothing() {
    let root = init_project("local");
    let doc_id = seed_document(&root);
    let before = seed_file_bytes(&root);
    let app = local_app(&root);

    // Repeated title without destination: 409 with identity, no write.
    let (status, _, body) = call_import(
        app.clone(),
        serde_json::json!({ "title": TITLE, "content": "# Copia\n" }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let parsed = json_body(&body);
    assert_eq!(parsed["existingId"], doc_id, "{body}");
    assert_eq!(parsed["existingTitle"], TITLE, "{body}");
    assert_eq!(seed_file_bytes(&root), before);

    // destination=replace with the wrong replaceId: 409, no write.
    let (status, _, body) = call_import(
        app.clone(),
        serde_json::json!({
            "title": TITLE, "content": "# Copia\n",
            "destination": "replace", "replaceId": "doc-999",
        }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(json_body(&body)["existingId"], doc_id, "{body}");
    assert_eq!(seed_file_bytes(&root), before);

    // destination=replace without replaceId: 400, no write.
    let (status, _, body) = call_import(
        app.clone(),
        serde_json::json!({
            "title": TITLE, "content": "# Copia\n", "destination": "replace",
        }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(seed_file_bytes(&root), before);

    // Empty (whitespace) title: 400, no write.
    let (status, _, body) = call_import(
        app.clone(),
        serde_json::json!({ "title": "   ", "content": "# Copia\n" }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(seed_file_bytes(&root), before);

    // Explicit create with the same title: 201 with a new id.
    let (status, _, body) = call_import(
        app.clone(),
        serde_json::json!({
            "title": TITLE, "content": "# Copia explicita\n",
            "destination": "create",
        }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let created = json_body(&body);
    assert_eq!(created["destination"], "create", "{body}");
    assert_ne!(created["id"].as_str(), Some(doc_id.as_str()), "{body}");
    // The seed file still holds the original body after create.
    assert_eq!(seed_file_bytes(&root), before);

    // Correct replace: 200 over the same record, body replaced.
    let (status, _, body) = call_import(
        app.clone(),
        serde_json::json!({
            "title": TITLE, "content": "# Reemplazo local\n",
            "destination": "replace", "replaceId": doc_id,
        }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(json_body(&body)["destination"], "replace", "{body}");
    let on_disk = String::from_utf8_lossy(&seed_file_bytes(&root)).to_string();
    assert!(
        on_disk.contains("# Reemplazo local\n"),
        "replaced body must reach disk: {on_disk}"
    );
    assert!(!on_disk.contains("# Original"), "old body replaced: {on_disk}");

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn gated_duplicate_without_write_is_uniform_404_never_a_409_oracle() {
    let root = init_project("gated");
    let doc_id = seed_document(&root);
    let before = seed_file_bytes(&root);
    let app = gated_app(&root);

    // Bob (authenticated, no WriteDocument on doc-1): every
    // duplicate answer is the uniform 404, without identity.
    for payload in [
        serde_json::json!({ "title": TITLE, "content": "# Copia\n" }),
        serde_json::json!({
            "title": TITLE, "content": "# Copia\n",
            "destination": "replace", "replaceId": "doc-999",
        }),
        serde_json::json!({
            "title": TITLE, "content": "# Copia\n",
            "destination": "replace", "replaceId": doc_id,
        }),
        serde_json::json!({
            "title": "Titulo inexistente R9-12", "content": "# Copia\n",
            "destination": "replace", "replaceId": "doc-999",
        }),
    ] {
        let (status, _, body) = call_import(app.clone(), payload, Some("tok-bob")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "bob import: {body}");
        assert!(
            !body.contains("existingId") && !body.contains("existingTitle")
                && !body.contains("existingPath"),
            "bob must never receive duplicate identity: {body}"
        );
        assert!(
            !body.contains(TITLE),
            "bob must never receive the withheld title: {body}"
        );
        assert_eq!(seed_file_bytes(&root), before, "bob import wrote");
    }

    // Alice (WriteDocument on doc-1) keeps the travelled answers.
    let (status, _, body) = call_import(
        app.clone(),
        serde_json::json!({ "title": TITLE, "content": "# Copia\n" }),
        Some("tok-alice"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(json_body(&body)["existingId"], doc_id, "{body}");
    assert_eq!(seed_file_bytes(&root), before);

    let (status, _, body) = call_import(
        app.clone(),
        serde_json::json!({
            "title": TITLE, "content": "# Copia\n",
            "destination": "replace", "replaceId": "doc-999",
        }),
        Some("tok-alice"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(json_body(&body)["existingId"], doc_id, "{body}");
    assert_eq!(seed_file_bytes(&root), before);

    let (status, _, body) = call_import(
        app.clone(),
        serde_json::json!({
            "title": TITLE, "content": "# Reemplazo gated\n",
            "destination": "replace", "replaceId": doc_id,
        }),
        Some("tok-alice"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(json_body(&body)["destination"], "replace", "{body}");
    let on_disk = String::from_utf8_lossy(&seed_file_bytes(&root)).to_string();
    assert!(
        on_disk.contains("# Reemplazo gated\n"),
        "alice replacement must reach disk: {on_disk}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn import_create_keeps_crlf_and_bom_bytes_verbatim_on_disk() {
    let root = init_project("bytes");
    seed_document(&root);
    let app = local_app(&root);

    let crlf = "# CRLF R9-12\r\n\r\nSegunda linea.\r\n";
    let (status, _, body) = call_import(
        app.clone(),
        serde_json::json!({ "title": "CRLF R9-12", "content": crlf }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let bom = "\u{feff}# BOM R9-12\n\nCon BOM inicial.\n";
    let (status, _, body) = call_import(
        app.clone(),
        serde_json::json!({ "title": "BOM R9-12", "content": bom }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let project = ProjectContext::open(&root).expect("load project");
    let store = DocumentStore::from_project(&project);
    for (title, content) in [("CRLF R9-12", crlf), ("BOM R9-12", bom)] {
        let document = store
            .list_documents()
            .expect("list documents")
            .into_iter()
            .find(|document| document.title == title)
            .unwrap_or_else(|| panic!("imported {title} must exist"));
        let bytes = fs::read(store.file_path(&document)).expect("read imported file");
        assert!(
            bytes
                .windows(content.len())
                .any(|window| window == content.as_bytes()),
            "{title} content must be stored byte for byte; file: {:?}",
            String::from_utf8_lossy(&bytes)
        );
    }

    let _ = fs::remove_dir_all(&root);
}
