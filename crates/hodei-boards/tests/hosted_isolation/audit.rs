//! Audit linkage test: actor, source, revision and outcome
//! are linked without secrets.

use super::*;

// ---- AC5: audit linkage -----------------------------------------------------

#[tokio::test]
async fn ac5_audit_links_actor_source_revision_outcome_without_secrets() {
    let root = copy_fixture("audit-link");
    let outside = temp_root("audit-outside");
    std::fs::write(outside.join("secret.md"), "outside").expect("outside file");
    let outside_name = outside
        .file_name()
        .expect("name")
        .to_string_lossy()
        .to_string();
    let sink = Arc::new(InMemoryAuditSink::new());
    let limits = HostedLimits::default().with_max_requests(3);
    let app = gated_app(&root, "acme", POLICY, limits, Arc::clone(&sink));
    // 1: per-record denial for bob.
    let (status, _, _) = call(
        app.clone(),
        "GET",
        Some("tok-bob-SECRET"),
        "/api/tasks/TASK-1",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // 2: traversal denial for alice.
    let (status, _, _) = call(
        app.clone(),
        "GET",
        Some("tok-alice-SECRET"),
        &format!("/api/project-file?path=../{outside_name}/secret.md"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // 3: callback denial (editor) for alice.
    let (status, _, _) = call(
        app.clone(),
        "POST",
        Some("tok-alice-SECRET"),
        "/api/docs/doc-1/open-in-editor",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // 4: allowed request consumes the last quota slot.
    let (status, _, _) = call(
        app.clone(),
        "GET",
        Some("tok-alice-SECRET"),
        "/api/tasks",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // 5: quota denial.
    let (status, _, _) = call(
        app.clone(),
        "GET",
        Some("tok-alice-SECRET"),
        "/api/tasks",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    // Unauthenticated is audited with the fixed identity, no token.
    let (status, _, _) = call(app.clone(), "GET", None, "/api/tasks", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let records = sink.records();
    let outcomes: Vec<&str> = records.iter().map(|r| r.outcome.as_str()).collect();
    for expected in [
        "denied",
        "traversal_denied",
        "callback_denied",
        "quota_denied",
    ] {
        assert!(outcomes.contains(&expected), "{outcomes:?}");
    }
    // Note: actor HRNs embed the account path; tokens must not appear.
    let raw = format!("{records:?}").to_lowercase();
    for secret in [
        "tok-alice-secret",
        "tok-bob-secret",
        "tok-carol-secret",
        "secret-marker-hdb33",
        "permit(",
    ] {
        assert!(!raw.contains(secret), "leaked {secret}");
    }
    let alice_records: Vec<_> = records
        .iter()
        .filter(|r| r.actor.contains("acme:User/alice"))
        .collect();
    assert!(!alice_records.is_empty(), "{records:?}");
    for record in &alice_records {
        assert_eq!(record.tenant, "acme");
        assert_eq!(record.actor_kind, "verified");
        assert_eq!(record.policy_revision.as_deref(), Some("rev-hdb33"));
        assert_eq!(
            record.source.as_ref().map(|s| s.to_string()).as_deref(),
            Some("src-main")
        );
    }
    assert!(
        records
            .iter()
            .any(|r| r.actor == "unauthenticated" && r.outcome == "unauthenticated"),
        "{records:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}
