//! HDB-36 (OPS-01) recovery contract over the local SQLite journal:
//! a file-level restore recovers a prepared-but-unconfirmed operation
//! with its source/ref identity, pending audit and confirmed head;
//! a new writer is refused while the pending operation is unresolved
//! and fences the old writer only after reconciliation; operational
//! receipts (execution requests) survive with dedup intact and a
//! projection rebuild loses nothing. The HTTP leg proves readiness
//! never claims ready while the operational store is corrupt.

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use axum::Router;
use hodei_boards::interfaces::local_api::{router, LocalApiState, DEFAULT_HOSTNAME};
use hodei_boards::task_execution;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_store::{
    payload_hash, ActorProvenance, AuditOutboxEvent, ConfirmOperation, ObservedOutcome,
    OpStoreError, OperationState, OperationStore, OperationalReceiptInput, PrepareOperation,
    ProjectionEntry, RebuildProjection, SourceProfile, SqliteOperationStore,
};
use tower::ServiceExt;

const REF: &str = "refs/heads/main";
const SOURCE: &str = "hrn:hodei:boards:global:acme:BacklogSource/ops-restore";

fn temp_root(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    std::env::temp_dir().join(format!(
        "hodei-boards-ops36-{tag}-{}-{nanos}",
        std::process::id()
    ))
}

fn prepare(key: &str, payload: &[u8], writer: &str, generation: i64) -> PrepareOperation {
    PrepareOperation {
        idempotency_key: key.to_string(),
        source_key: SOURCE.to_string(),
        ref_name: REF.to_string(),
        payload: payload.to_vec(),
        profile: SourceProfile::ServiceManaged,
        expected_old_ref_value: None,
        writer_id: writer.to_string(),
        generation,
    }
}

fn audit_event(event_id: &str, operation_key: &str) -> AuditOutboxEvent {
    AuditOutboxEvent {
        event_id: event_id.to_string(),
        operation_key: Some(operation_key.to_string()),
        action: "task.mutate".to_string(),
        provenance: ActorProvenance::ExternalDeclared {
            declared_author: "ops-restore-test".to_string(),
        },
        source_key: Some(SOURCE.to_string()),
        outcome: "prepared".to_string(),
        confirmed_commit: None,
        confirmed_ref_value: None,
    }
}

fn request_receipt(payload: &[u8]) -> OperationalReceiptInput {
    OperationalReceiptInput {
        idempotency_key: "exec:req-1".to_string(),
        source_key: SOURCE.to_string(),
        ref_name: REF.to_string(),
        kind: "execution-request".to_string(),
        payload: payload.to_vec(),
        detail: "{\"request\":\"exec-1\"}".to_string(),
    }
}

fn copy_db_files(from: &Path, to: &Path) {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).expect("restored dir");
    }
    for suffix in ["", "-wal", "-shm"] {
        let src = PathBuf::from(format!("{}{suffix}", from.display()));
        if src.exists() {
            let dst = PathBuf::from(format!("{}{suffix}", to.display()));
            std::fs::copy(&src, &dst).expect("copy db file");
        }
    }
}

/// AC3 (SQLite leg): prepare without confirm, back up the database
/// file, restore it elsewhere, and prove recovery plus fencing.
#[tokio::test]
async fn restore_recovers_pending_and_fences_old_writer() {
    let root = temp_root("journal");
    let db_path = root.join("operational").join("state.db");
    let restored_path = root.join("restored").join("state.db");

    {
        let store = SqliteOperationStore::open_local(&db_path).expect("open store");
        let lease = store
            .acquire_writer(SOURCE, REF, "writer-old", None, 0)
            .await
            .expect("acquire old writer");
        assert_eq!(lease.generation, 1);
        store
            .prepare_and_enqueue_audit(
                prepare("op-pending", b"pending-payload", "writer-old", 1),
                Some(audit_event("ev-pending", "op-pending")),
            )
            .await
            .expect("prepare pending");
        store
            .prepare_and_enqueue_audit(prepare("op-done", b"done-payload", "writer-old", 1), None)
            .await
            .expect("prepare done");
        store
            .confirm_and_enqueue_audit(
                ConfirmOperation {
                    idempotency_key: "op-done".to_string(),
                    writer_id: "writer-old".to_string(),
                    generation: 1,
                    confirmed_commit: "commit-1".to_string(),
                    confirmed_ref_value: "ref-1".to_string(),
                    expected_old_ref_value: None,
                },
                None,
            )
            .await
            .expect("confirm done");
        store
            .record_operational_receipt(request_receipt(b"request-payload"))
            .await
            .expect("record execution request");
    }
    copy_db_files(&db_path, &restored_path);

    let store = SqliteOperationStore::open_local(&restored_path).expect("open restored store");
    let pending = store
        .get("op-pending")
        .await
        .expect("get pending")
        .expect("pending recovered");
    assert_eq!(pending.state, OperationState::Prepared);
    assert_eq!(pending.source_key, SOURCE);
    assert_eq!(pending.ref_name, REF);
    assert_eq!(pending.payload_hash, payload_hash(b"pending-payload"));
    let unresolved = store.unresolved(SOURCE, REF).await.expect("unresolved");
    assert_eq!(unresolved.len(), 1);
    assert_eq!(unresolved[0].idempotency_key, "op-pending");
    assert_eq!(
        store.confirmed_head(SOURCE, REF).await.expect("head"),
        Some("ref-1".to_string())
    );
    let pending_audit = store.pending_audit().await.expect("pending audit");
    assert!(
        pending_audit
            .iter()
            .any(|r| r.event.event_id == "ev-pending" && !r.delivered),
        "audit outbox recovered undelivered: {pending_audit:?}"
    );
    let stored = store
        .operational_receipt("exec:req-1")
        .await
        .expect("receipt lookup")
        .expect("execution request recovered");
    assert_eq!(stored.detail, "{\"request\":\"exec-1\"}");

    // AC3: no new writer is accepted while the restored operation is
    // unresolved; reconciliation happens before writers.
    let expected_new = store.current_writer(SOURCE, REF).await.expect("read lease");
    let err = store
        .acquire_writer(SOURCE, REF, "writer-new", expected_new, 0)
        .await
        .expect_err("new writer refused while pending");
    assert!(
        matches!(err, OpStoreError::UnresolvedEffects { .. }),
        "expected UnresolvedEffects, got {err:?}"
    );
    let reconciled = store
        .reconcile(
            "op-pending",
            ObservedOutcome::Present {
                confirmed_commit: "commit-2".to_string(),
                confirmed_ref_value: "ref-2".to_string(),
            },
        )
        .await
        .expect("reconcile pending");
    assert_eq!(reconciled.state, OperationState::Confirmed);

    let expected_new = store.current_writer(SOURCE, REF).await.expect("read lease");
    let lease = store
        .acquire_writer(SOURCE, REF, "writer-new", expected_new, 0)
        .await
        .expect("new writer after reconcile");
    assert_eq!(lease.generation, 2, "successor fences the old writer");
    let err = store
        .prepare_and_enqueue_audit(prepare("op-stale", b"stale", "writer-old", 1), None)
        .await
        .expect_err("old generation fenced");
    assert!(
        matches!(err, OpStoreError::StaleGeneration { .. }),
        "expected StaleGeneration, got {err:?}"
    );

    // AC3: reindexing (projection rebuild) repeats no execution and
    // loses no confirmed receipt; the outbox dedup stays intact.
    let rebuild = RebuildProjection {
        source_key: SOURCE.to_string(),
        ref_name: REF.to_string(),
        confirmed_commit: "commit-1".to_string(),
        confirmed_ref_value: "ref-1".to_string(),
        entries: vec![ProjectionEntry {
            item_id: "task-1".to_string(),
            content: "rebuilt".to_string(),
        }],
    };
    let head = store
        .rebuild_projection(rebuild)
        .await
        .expect("rebuild projection");
    assert_eq!(head.entries.len(), 1);
    store
        .clear_projection(SOURCE, REF)
        .await
        .expect("clear projection");
    assert!(
        store
            .operational_receipt("exec:req-1")
            .await
            .expect("receipt after reindex")
            .is_some(),
        "confirmed receipt survives reindex"
    );
    let replay = store
        .record_operational_receipt(request_receipt(b"request-payload"))
        .await
        .expect("dedup replay");
    assert_eq!(replay.payload_hash, payload_hash(b"request-payload"));
    let err = store
        .record_operational_receipt(request_receipt(b"different-payload"))
        .await
        .expect_err("conflicting payload rejected");
    assert!(
        matches!(err, OpStoreError::PayloadMismatch { .. }),
        "expected PayloadMismatch, got {err:?}"
    );

    drop(store);
    let _ = std::fs::remove_dir_all(&root);
}

const FIXTURE_CONFIG: &str =
    include_str!("../../../compat/fixtures/minimal-project/backlog/config.yml");

fn fixture_project() -> (PathBuf, ProjectContext) {
    let root = temp_root("http");
    let backlog = root.join("backlog");
    for dir in [
        "tasks",
        "drafts",
        "docs",
        "decisions",
        "milestones",
        "archive",
    ] {
        std::fs::create_dir_all(backlog.join(dir)).expect("fixture dir");
    }
    std::fs::write(backlog.join("config.yml"), FIXTURE_CONFIG).expect("fixture config");
    let project = ProjectContext::open(&root).expect("fixture project");
    (root, project)
}

async fn get(app: Router, path: &str) -> (StatusCode, String) {
    let response = app
        .oneshot(
            Request::builder()
                .uri(path)
                .header("host", "127.0.0.1")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("oneshot");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).to_string())
}

/// AC4: health stays 200 while readiness honestly reports 503 under a
/// corrupt operational store, then recovers after restore. Metrics
/// mirror the same readiness and expose no secrets.
#[tokio::test]
async fn readiness_is_honest_under_store_corruption() {
    let (root, project) = fixture_project();
    let db_path = task_execution::local_store_path(&project);
    drop(SqliteOperationStore::open_local(&db_path).expect("seed valid store"));

    let state = LocalApiState::new(
        project.clone(),
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let app = router(state);

    let (status, body) = get(app.clone(), "/healthz").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("\"ok\""), "health body: {body}");
    let (status, body) = get(app.clone(), "/readyz").await;
    assert_eq!(status, StatusCode::OK, "ready body: {body}");
    let ready: serde_json::Value = serde_json::from_str(&body).expect("ready json");
    assert_eq!(ready["ready"], serde_json::json!(true));
    let (status, body) = get(app.clone(), "/metrics").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("hodei_boards_ready 1"), "metrics: {body}");
    assert!(
        body.contains("hodei_boards_version_info"),
        "metrics: {body}"
    );

    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(PathBuf::from(format!("{}{suffix}", db_path.display())));
    }
    std::fs::write(&db_path, b"not-a-sqlite-database").expect("corrupt store");

    let (status, _) = get(app.clone(), "/healthz").await;
    assert_eq!(status, StatusCode::OK, "liveness survives corruption");
    let (status, body) = get(app.clone(), "/readyz").await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "ready body: {body}"
    );
    let ready: serde_json::Value = serde_json::from_str(&body).expect("ready json");
    assert_eq!(ready["ready"], serde_json::json!(false));
    assert_eq!(ready["store"], serde_json::json!("unavailable"));
    let (_, body) = get(app.clone(), "/metrics").await;
    assert!(body.contains("hodei_boards_ready 0"), "metrics: {body}");

    // Restore: a valid store file (the runner restores real backup
    // files end to end) flips readiness back without a restart.
    std::fs::remove_file(&db_path).expect("remove corrupt");
    drop(SqliteOperationStore::open_local(&db_path).expect("restored store"));
    let (status, body) = get(app.clone(), "/readyz").await;
    assert_eq!(status, StatusCode::OK, "ready body after restore: {body}");

    let (status, body) = get(app.clone(), "/api/capabilities").await;
    assert_eq!(status, StatusCode::OK, "capabilities body: {body}");
    let caps: serde_json::Value = serde_json::from_str(&body).expect("capabilities json");
    assert_eq!(caps["servingProfile"], serde_json::json!("local"));
    assert_eq!(caps["requires"]["artifacts"], serde_json::json!(false));
    assert_eq!(caps["requires"]["factory"], serde_json::json!(false));
    assert_eq!(caps["requires"]["graph"], serde_json::json!(false));
    assert_eq!(
        caps["capabilities"]["hostedHttpServer"],
        serde_json::json!(false)
    );

    // An uninitialized state never reports ready.
    let cold = LocalApiState::uninitialized(
        root.clone(),
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let (status, body) = get(router(cold), "/readyz").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "cold body: {body}");
    let ready: serde_json::Value = serde_json::from_str(&body).expect("ready json");
    assert_eq!(ready["initialized"], serde_json::json!(false));

    let _ = std::fs::remove_dir_all(&root);
    let _ = Arc::new(());
}
