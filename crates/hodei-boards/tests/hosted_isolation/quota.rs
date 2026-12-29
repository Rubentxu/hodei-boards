//! Quota tests: chunked payloads without Content-Length are
//! rejected, per-tenant request/payload/indexing limits
//! isolate tenants, and cancellation frees the permit
//! without touching confirmed writes.

use super::*;

/// Like `call`, but sends the body with no Content-Length header at
/// all (the chunked-transfer shape): only the real frames count.
async fn call_no_content_length(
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
            builder = builder.header("content-type", "application/json");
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

#[tokio::test]
async fn ac3_chunked_payload_without_content_length_rejected() {
    let root = copy_fixture("quota-chunked");
    let sink = Arc::new(InMemoryAuditSink::new());
    let limits = HostedLimits::default()
        .with_max_requests(100)
        .with_max_payload_bytes(64);
    let app = gated_app(&root, "acme", POLICY, limits, Arc::clone(&sink));
    let tasks_dir = root.join("backlog/tasks");
    let before = std::fs::read_dir(&tasks_dir).expect("tasks").count();
    let big_body = format!(
        "{{\"title\":\"Big\",\"description\":\"{}\"}}",
        "x".repeat(512)
    );
    let (status, _, body) = call_no_content_length(
        app.clone(),
        "POST",
        Some("tok-alice-SECRET"),
        "/api/tasks",
        Some(&big_body),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    assert_eq!(
        std::fs::read_dir(&tasks_dir).expect("tasks").count(),
        before,
        "chunked oversized payload must not write"
    );
    assert!(
        sink.records()
            .iter()
            .any(|r| r.outcome == "payload_too_large"),
        "{:?}",
        sink.records()
    );
    // Positive control: a small headerless body still creates.
    let (status, _, body) = call_no_content_length(
        app,
        "POST",
        Some("tok-alice-SECRET"),
        "/api/tasks",
        Some("{\"title\":\"Chunked Ok\"}"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        std::fs::read_dir(&tasks_dir).expect("tasks").count(),
        before + 1
    );
    let _ = std::fs::remove_dir_all(&root);
}

// ---- AC3: quotas and cancellation -----------------------------------------

#[tokio::test]
async fn ac3_request_quota_exhausts_one_tenant_other_tenant_continues() {
    let root = copy_fixture("quota-tenants");
    let sink = Arc::new(InMemoryAuditSink::new());
    let limits = HostedLimits::default().with_max_requests(3);
    let app = gated_app(&root, "acme", POLICY, limits.clone(), Arc::clone(&sink));
    for _ in 0..3 {
        let (status, _, body) = call(
            app.clone(),
            "GET",
            Some("tok-alice-SECRET"),
            "/api/tasks",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, _, body) = call(
        app.clone(),
        "GET",
        Some("tok-alice-SECRET"),
        "/api/tasks",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert!(body.contains("quota"), "{body}");
    assert!(
        sink.records()
            .iter()
            .any(|r| r.outcome == "quota_denied" && r.tenant == "acme"),
        "{:?}",
        sink.records()
    );
    // A second tenant (own gate/scope) is unaffected.
    let other_sink = Arc::new(InMemoryAuditSink::new());
    let other_root = copy_fixture("quota-other");
    let other_app = gated_app(&other_root, "other", POLICY_OTHER, limits, other_sink);
    let (status, _, body) = call(
        other_app,
        "GET",
        Some("tok-carol-SECRET"),
        "/api/tasks",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&other_root);
}

#[tokio::test]
async fn ac3_payload_quota_rejects_cleanly_without_partial_write() {
    let root = copy_fixture("quota-payload");
    let sink = Arc::new(InMemoryAuditSink::new());
    let limits = HostedLimits::default()
        .with_max_requests(100)
        .with_max_payload_bytes(64);
    let app = gated_app(&root, "acme", POLICY, limits, Arc::clone(&sink));
    let tasks_dir = root.join("backlog/tasks");
    let before = std::fs::read_dir(&tasks_dir).expect("tasks").count();
    let big_body = format!("{{\"title\":\"{}\"}}", "x".repeat(512));
    let (status, _, body) = call(
        app,
        "POST",
        Some("tok-alice-SECRET"),
        "/api/tasks",
        Some(&big_body),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
    let after = std::fs::read_dir(&tasks_dir).expect("tasks").count();
    assert_eq!(before, after, "rejected payload must not write");
    assert!(
        sink.records()
            .iter()
            .any(|r| r.outcome == "payload_too_large"),
        "{:?}",
        sink.records()
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ac3_indexing_quota_limits_search_work_per_tenant() {
    let root = copy_fixture("quota-index");
    let sink = Arc::new(InMemoryAuditSink::new());
    let limits = HostedLimits::default().with_index_per_op(1, 1_000_000);
    let app = gated_app(&root, "acme", POLICY, limits, Arc::clone(&sink));
    let (status, _, body) = call(
        app,
        "GET",
        Some("tok-alice-SECRET"),
        "/api/search?query=Alpha",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert!(
        sink.records()
            .iter()
            .any(|r| r.action == "hosted.search" && r.outcome == "quota_denied"),
        "{:?}",
        sink.records()
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ac3_cancellation_frees_permit_and_preserves_confirmed_write() {
    use hodei_boards_backlog::evidence::FileEvidenceStore;
    let base = temp_root("cancel");
    let backlog = base.join("backlog");
    std::fs::create_dir_all(&backlog).expect("backlog");
    let store = FileEvidenceStore::new(backlog.clone());
    store
        .append(evidence_record("TASK-1", "ev-confirmed-1"))
        .expect("confirmed write before cancellation");

    let sink = Arc::new(InMemoryAuditSink::new());
    let limits = HostedLimits::default().with_max_concurrent(1);
    let gate = gated_gate("acme", POLICY, "rev-hdb33", limits, Arc::clone(&sink));
    let context = context_for("tok-alice-SECRET").await;
    let flag = CancellationFlag::new();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
    let worker_flag = flag.clone();
    let worker_gate = Arc::clone(&gate);
    let worker_context = context.clone();
    let worker = tokio::spawn(async move {
        let _permit = worker_gate
            .try_acquire_request(&worker_context, None)
            .expect("permit");
        let _ = started_tx.send(());
        let mut outcome = Ok(());
        while outcome.is_ok() {
            outcome = worker_flag.check();
            if outcome.is_ok() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        }
        outcome
    });
    started_rx.await.expect("worker started");
    assert_eq!(
        gate.try_acquire_request(&context, None).err(),
        Some(QuotaError::ConcurrencyLimit),
        "slot held by the running query"
    );
    flag.cancel();
    let outcome = worker.await.expect("worker joined");
    assert_eq!(
        outcome.err(),
        Some(QuotaError::Cancelled),
        "cancelled query must not report success"
    );
    gate.audit_event(Some(&context), "hosted.search", "cancelled");
    assert_eq!(gate.quotas().concurrent("acme"), 0, "permit released");
    gate.try_acquire_request(&context, None)
        .expect("slot reusable after cancellation");
    // The previously confirmed write survives the cancellation.
    assert_eq!(store.load("TASK-1").expect("load").len(), 1);
    assert!(
        sink.records().iter().any(|r| r.outcome == "cancelled"),
        "{:?}",
        sink.records()
    );
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn tenant_quota_hard_bound_purges_expired_and_evicts_idle() {
    // HDB-307 AC6: tracked tenants stay bounded; expired idle
    // tenants purge on the hot path; at the bound with no expired
    // tenant the least recently seen idle tenant is evicted.
    let limits = HostedLimits {
        window: std::time::Duration::from_millis(1),
        ..HostedLimits::for_tests()
    };
    let quota = Arc::new(TenantQuota::new(limits));
    for index in 0..TENANT_QUOTA_MAX_TENANTS {
        drop(
            quota
                .try_acquire(&format!("tenant-{index}"), None)
                .expect("admit"),
        );
    }
    assert_eq!(quota.tracked_tenants(), TENANT_QUOTA_MAX_TENANTS);
    std::thread::sleep(std::time::Duration::from_millis(10));
    // Hot path: the next new tenant purges every expired idle one.
    drop(quota.try_acquire("tenant-new", None).expect("admit after purge"));
    assert_eq!(quota.tracked_tenants(), 1, "expired tenants purged");

    // Hard bound without expiry: idle LRU eviction keeps the cap.
    let quota = Arc::new(TenantQuota::new(HostedLimits::default()));
    for index in 0..TENANT_QUOTA_MAX_TENANTS {
        drop(
            quota
                .try_acquire(&format!("tenant-{index}"), None)
                .expect("admit"),
        );
    }
    assert_eq!(quota.tracked_tenants(), TENANT_QUOTA_MAX_TENANTS);
    let newest_permit = quota.try_acquire("tenant-last", None).expect("admit newest");
    assert_eq!(quota.tracked_tenants(), TENANT_QUOTA_MAX_TENANTS);
    assert_eq!(quota.concurrent("tenant-last"), 1);
    drop(newest_permit);
    // tenant-0 was the least recently seen idle tenant: evicted,
    // so its window restarts instead of reporting rate-limited.
    drop(quota.try_acquire("tenant-0", None).expect("evicted re-admits"));
    assert_eq!(quota.tracked_tenants(), TENANT_QUOTA_MAX_TENANTS);
}

#[test]
fn tenant_quota_purge_never_drops_busy_tenant() {
    // HDB-307 AC6: an expired but busy tenant survives the purge.
    let limits = HostedLimits {
        window: std::time::Duration::from_millis(1),
        ..HostedLimits::for_tests()
    };
    let quota = Arc::new(TenantQuota::new(limits));
    let _permit = quota.try_acquire("busy", None).expect("admit busy");
    drop(quota.try_acquire("idle", None).expect("admit idle"));
    std::thread::sleep(std::time::Duration::from_millis(10));
    assert_eq!(quota.purge_expired_tenants(), 1, "only the idle tenant");
    assert_eq!(quota.tracked_tenants(), 1);
    assert_eq!(quota.concurrent("busy"), 1);
    assert_eq!(QuotaError::TenantCapacityExceeded.http_status(), 429);
    assert_eq!(
        QuotaError::TenantCapacityExceeded.audit_outcome(),
        "quota_denied"
    );
}
