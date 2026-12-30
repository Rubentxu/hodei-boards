//! Focal contract for the document revision fence (HDB-322 / R9-13):
//!
//! - `GET /api/docs/{id}` serves `revision`, the SHA-256 of the
//!   stored file bytes — the same digest `expectedRevision` is
//!   checked against on update.
//! - `PUT /api/docs/{id}` with the served revision writes and
//!   answers 200 with the new revision; with a stale revision it
//!   answers 409 and the file stays byte-for-byte unchanged (no
//!   false success, no silent overwrite). Without a revision the
//!   legacy unfenced write still works.
//! - A fenced PUT whose stored bytes cannot be read back as text
//!   inside the update (the listing still resolves the document,
//!   but the strict re-read fails) answers 409 and writes nothing:
//!   the fence is never skipped into recreating the file. A file
//!   deleted between requests instead answers 404 (resolution
//!   fails before the fence) and is likewise never recreated.

use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::{DocumentCreateInput, DocumentStore};
use serde_json::{json, Value};
use tower::ServiceExt;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const TITLE: &str = "Guía de revisión de cambios";

fn unique_dir(label: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb322-{label}-{}-{id}",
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
        "project_name: \"RevisionTest\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .expect("write config");
    root
}

fn seed_document(root: &Path) -> String {
    let project = ProjectContext::open(root).expect("load project");
    let store = DocumentStore::from_project(&project);
    let document = store
        .create_document(DocumentCreateInput {
            title: TITLE.to_string(),
            content: Some("# Original\n".to_string()),
            doc_type: Some("guide".to_string()),
            path: None,
            tags: None,
        })
        .expect("seed document");
    assert_eq!(document.id, "doc-1");
    document.id
}

fn seed_file_path(root: &Path) -> PathBuf {
    let project = ProjectContext::open(root).expect("load project");
    let store = DocumentStore::from_project(&project);
    let document = store
        .list_documents()
        .expect("list documents")
        .into_iter()
        .find(|document| document.id == "doc-1")
        .expect("doc-1 must exist");
    store.file_path(&document)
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

async fn call(
    app: axum::Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1");
    if body.is_some() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    let response = app
        .oneshot(
            builder
                .body(Body::from(
                    body.map(|value| value.to_string()).unwrap_or_default(),
                ))
                .expect("body"),
        )
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .expect("bytes");
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

#[tokio::test]
async fn served_revision_fences_put_and_stale_put_writes_nothing() {
    let root = init_project("fence");
    seed_document(&root);
    let app = local_app(&root);

    // The read serves the revision of the stored bytes.
    let (status, read) = call(app.clone(), "GET", "/api/docs/doc-1", None).await;
    assert_eq!(status, StatusCode::OK, "GET answers 200: {read}");
    let served = read["revision"].as_str().expect("revision served");
    assert_eq!(served, sha256_hex(&seed_file_bytes(&root)));

    // A stale fence answers 409 and writes nothing.
    let before = seed_file_bytes(&root);
    let (status, conflict) = call(
        app.clone(),
        "PUT",
        "/api/docs/doc-1",
        Some(json!({ "content": "# Concurrente\n", "expectedRevision": "0".repeat(64) })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "stale PUT answers 409: {conflict}");
    assert_eq!(seed_file_bytes(&root), before, "409 must not write a byte");

    // The served fence writes and the response carries the new one.
    let (status, written) = call(
        app.clone(),
        "PUT",
        "/api/docs/doc-1",
        Some(json!({ "content": "# Cercado\n", "expectedRevision": served })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "fenced PUT answers 200: {written}");
    assert_eq!(
        written["revision"].as_str().expect("new revision served"),
        sha256_hex(&seed_file_bytes(&root))
    );
    assert_ne!(seed_file_bytes(&root), before);

    // The legacy unfenced write still works (no revision sent).
    let (status, _) = call(
        app,
        "PUT",
        "/api/docs/doc-1",
        Some(json!({ "content": "# Libre\n" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

/// Goldfish correction (HDB-322): a fenced PUT must never skip the
/// fence when the stored bytes cannot be re-read inside the update.
/// Appending invalid UTF-8 to the body keeps the document
/// resolvable (the listing decodes lossily) while the strict
/// re-read fails, so the update window sees no original source:
/// the fenced PUT answers 409 and the bytes stay untouched
/// instead of recreating the file. Deleting the file between
/// requests answers 404 at resolution and never recreates it.
#[tokio::test]
async fn fenced_put_with_unreadable_bytes_conflicts_and_writes_nothing() {
    let root = init_project("unreadable");
    seed_document(&root);
    let app = local_app(&root);
    let file_path = seed_file_path(&root);

    // Corrupt the body bytes after the frontmatter (invalid UTF-8).
    let mut corrupted = seed_file_bytes(&root);
    corrupted.extend_from_slice(&[0xff, 0xfe]);
    fs::write(&file_path, &corrupted).expect("corrupt seed file");

    // The read still resolves doc-1 and serves the raw-byte revision.
    let (status, read) = call(app.clone(), "GET", "/api/docs/doc-1", None).await;
    assert_eq!(status, StatusCode::OK, "GET answers 200: {read}");
    let served = read["revision"]
        .as_str()
        .expect("revision served for corrupted bytes");
    assert_eq!(served, sha256_hex(&corrupted));

    // The fenced PUT with that very revision conflicts (409) and
    // writes nothing: no skip, no recreation.
    let (status, conflict) = call(
        app.clone(),
        "PUT",
        "/api/docs/doc-1",
        Some(json!({ "content": "# Nuevo\n", "expectedRevision": served })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "unreadable-bytes PUT answers 409: {conflict}"
    );
    assert_eq!(
        fs::read(&file_path).expect("read corrupted file"),
        corrupted,
        "409 must not write a byte"
    );

    // Deleting the file between requests: resolution answers 404
    // and the fenced PUT does not recreate the file.
    fs::remove_file(&file_path).expect("delete seed file");
    let (status, missing) = call(
        app,
        "PUT",
        "/api/docs/doc-1",
        Some(json!({ "content": "# Nuevo\n", "expectedRevision": served })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "deleted-file PUT answers 404: {missing}"
    );
    assert!(
        !file_path.exists(),
        "404 must not recreate the deleted file"
    );
}
