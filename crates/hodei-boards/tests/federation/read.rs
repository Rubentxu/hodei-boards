//! Federation read-view contract tests: coverage, navigation,
//! per-source revisions and symlinked tasks directory reads.

use super::*;

#[tokio::test]
async fn ac2_failures_permission_and_limits_report_partial_or_unknown_coverage_without_false_absence(
) {
    let registry = registry_with_sources_ab_and_project().await;
    let adapter = Arc::new(TestAdapter::new());
    let git_rev = SourceRevision::git_sha("0123456789abcdef0123456789abcdef01234567", "HEAD")
        .expect("git rev");
    let provider_rev = SourceRevision::provider_generation("jira", "gen-1").expect("provider rev");
    adapter.insert(
        &source_hrn("src-a"),
        snapshot("src-a", git_rev.clone(), &[("HDB-1", "Alpha available")]),
    );
    adapter.insert(
        &source_hrn("src-b"),
        snapshot(
            "src-b",
            provider_rev.clone(),
            &[("JIRA-1", "Beta secret title")],
        ),
    );
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY),
        registry.service.clone(),
        adapter.clone(),
    ));
    let router_app = app(registry.service.clone(), federation.clone());
    let alice = context_for("alice").await;

    let first = federation
        .query_json(&alice, Some(&project_hrn()), 1_000)
        .expect("initial query");
    assert_eq!(first["coverage"]["status"], json!("complete"));
    assert_eq!(first["providers"].as_array().expect("providers").len(), 2);

    for failure in [
        ProviderFailure::Unavailable,
        ProviderFailure::PermissionDenied,
        ProviderFailure::LimitExhausted,
    ] {
        adapter.fail(&source_hrn("src-b"), Some(failure));
        let (status, text) = http_json(
            router_app.clone(),
            "GET",
            Some("alice"),
            "/projects/acme/proj/federation",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{text}");
        let body = parse(&text);
        assert_eq!(body["coverage"]["status"], json!("partial"), "{body}");
        assert_eq!(body["coverage"]["partial"], json!(true));
        assert_eq!(body["coverage"]["failedSources"], json!(1));
        let items = body["items"].as_array().expect("items");
        assert_eq!(
            items.len(),
            1,
            "available provider result must remain: {body}"
        );
        assert_eq!(items[0]["title"], json!("Alpha available"));
        let failed = body["providers"]
            .as_array()
            .expect("providers")
            .iter()
            .find(|provider| provider["sourceId"] == json!("src-b"))
            .expect("failed provider");
        assert_eq!(failed["status"], json!(failure.as_str()));
        assert_eq!(failed["error"], json!(failure.as_str()));
        assert_eq!(
            failed["revision"]["value"],
            json!(provider_rev.value()),
            "last known provider revision is preserved on failure"
        );
        assert!(failed["freshness"]["ageSeconds"].as_u64().is_some());
        // Never report the failed provider as an empty complete source.
        assert_ne!(failed["indexState"], json!("rebuilt"));
    }

    // Source-level permission denial must not reveal the source identity or
    // its withheld titles, yet coverage must stay partial rather than absent.
    adapter.fail(&source_hrn("src-b"), None);
    let denied = Arc::new(FederationService::new(
        authorizer(POLICY_NO_SRC_B),
        registry.service.clone(),
        adapter.clone(),
    ));
    let (status, text) = http_json(
        app(registry.service.clone(), denied),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = parse(&text);
    assert_eq!(body["coverage"]["status"], json!("partial"), "{body}");
    assert_eq!(body["coverage"]["withheldSources"], json!(1));
    assert_eq!(body["items"].as_array().expect("items").len(), 1);
    assert!(
        !text.contains("src-b"),
        "denied source must stay unnamed: {text}"
    );
    assert!(
        !text.contains("Beta secret title"),
        "denied content must stay withheld: {text}"
    );
    let denied_provider = body["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|provider| provider["status"] == json!("permission-denied"))
        .expect("permission-denied provider");
    assert_eq!(denied_provider["sourceId"], Value::Null);
    assert_eq!(denied_provider["sourceHrn"], Value::Null);

    // When no provider can be observed, coverage is unknown, never a false
    // absence of work.
    adapter.fail(&source_hrn("src-a"), Some(ProviderFailure::Unavailable));
    adapter.fail(&source_hrn("src-b"), Some(ProviderFailure::LimitExhausted));
    let unknown = federation
        .query_json(&alice, Some(&project_hrn()), 1_500)
        .expect("unknown query");
    assert_eq!(unknown["coverage"]["status"], json!("unknown"), "{unknown}");
    assert_eq!(unknown["items"].as_array().expect("items").len(), 0);
}

#[tokio::test]
async fn ac2_withheld_item_within_readable_source_reports_partial_without_leaking_title() {
    let registry = registry_with_sources_ab_and_project().await;
    let adapter = Arc::new(TestAdapter::new());
    let git_rev = SourceRevision::git_sha("0123456789abcdef0123456789abcdef01234567", "HEAD")
        .expect("git rev");
    let provider_rev = SourceRevision::provider_generation("jira", "gen-1").expect("provider rev");
    adapter.insert(
        &source_hrn("src-a"),
        snapshot("src-a", git_rev, &[("HDB-1", "Owner task")]),
    );
    adapter.insert(
        &source_hrn("src-b"),
        snapshot("src-b", provider_rev, &[("JIRA-1", "Beta secret title")]),
    );
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY_SOURCE_WITHOUT_ITEM),
        registry.service.clone(),
        adapter,
    ));
    let app = app(registry.service.clone(), federation);

    let (status, text) = http_json(
        app,
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = parse(&text);
    assert_eq!(body["coverage"]["status"], json!("partial"), "{body}");
    assert_eq!(body["coverage"]["failedSources"], json!(0));
    assert_eq!(body["coverage"]["withheldSources"], json!(0));
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["title"], json!("Owner task"));
    assert!(
        !text.contains("Beta secret title"),
        "withheld item title must not leak: {text}"
    );
    let src_b = body["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|provider| provider["sourceId"] == json!("src-b"))
        .expect("src-b provider");
    assert_eq!(src_b["status"], json!("ok"));
    assert_eq!(src_b["withheldItems"], json!(1));
}

#[tokio::test]
async fn ac4_clear_and_rebuild_index_recovers_same_authorized_view_without_side_effects() {
    let root = scratch("ac4");
    let fixture_a = git_project(&root.join("a"), "Alpha", "HDB", &[("HDB-1", "Alpha one")]);
    let fixture_b = git_project(&root.join("b"), "Beta", "HDB", &[("HDB-1", "Beta one")]);
    let registry = registry_with_two_git_sources(&fixture_a, &fixture_b).await;
    let adapter = Arc::new(LocalGitSourceAdapter::new());
    adapter.insert(&source_hrn("src-a"), &fixture_a.root);
    adapter.insert(&source_hrn("src-b"), &fixture_b.root);
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY),
        registry.service.clone(),
        adapter,
    ));
    let web_app = app(registry.service.clone(), federation.clone());
    let alice = context_for("alice").await;

    let before = federation
        .query_json(&alice, Some(&project_hrn()), 2_000)
        .expect("initial query");
    let bytes_a = fs::read(&fixture_a.task_path).expect("a bytes");
    let bytes_b = fs::read(&fixture_b.task_path).expect("b bytes");
    let head_a = git_head(&fixture_a.root);
    let head_b = git_head(&fixture_b.root);

    federation.clear_index(&alice);
    let after = federation
        .rebuild_json(&alice, Some(&project_hrn()), 2_000)
        .expect("rebuilt query");

    assert_eq!(
        before, after,
        "rebuild must recover the same authorized view"
    );
    assert_eq!(
        fs::read(&fixture_a.task_path).expect("a bytes after"),
        bytes_a,
        "rebuild must not write task files"
    );
    assert_eq!(
        fs::read(&fixture_b.task_path).expect("b bytes after"),
        bytes_b,
        "rebuild must not write task files"
    );
    assert_eq!(
        git_head(&fixture_a.root),
        head_a,
        "rebuild must not move refs"
    );
    assert_eq!(
        git_head(&fixture_b.root),
        head_b,
        "rebuild must not move refs"
    );

    // The rebuild is also consumable through the hosted HTTP interface.
    let (status, text) = http_json(
        web_app,
        "POST",
        Some("alice"),
        "/projects/acme/proj/federation/rebuild",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let rebuilt = parse(&text);
    assert_eq!(rebuilt["atomicSnapshot"], json!(false));
    assert_eq!(rebuilt["items"].as_array().expect("items").len(), 2);
    assert_eq!(git_head(&fixture_a.root), head_a);
    assert_eq!(git_head(&fixture_b.root), head_b);
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ac5_navigation_distinguishes_planning_repository_code_repositories_and_views() {
    let root = scratch("ac5");
    let fixture_a = git_project(&root.join("a"), "Alpha", "HDB", &[("HDB-1", "Alpha one")]);
    let fixture_b = git_project(&root.join("b"), "Beta", "HDB", &[("HDB-1", "Beta one")]);
    let registry = registry_with_two_git_sources(&fixture_a, &fixture_b).await;
    let adapter = Arc::new(LocalGitSourceAdapter::new());
    adapter.insert(&source_hrn("src-a"), &fixture_a.root);
    adapter.insert(&source_hrn("src-b"), &fixture_b.root);
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY),
        registry.service.clone(),
        adapter,
    ));
    let app = app(registry.service.clone(), federation.clone());

    let (status, text) = http_json(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = parse(&text);
    let navigation = body["navigation"].as_array().expect("navigation");
    let planning: Vec<&Value> = navigation
        .iter()
        .filter(|entry| entry["kind"] == json!("planning-repository"))
        .collect();
    let code: Vec<&Value> = navigation
        .iter()
        .filter(|entry| entry["kind"] == json!("code-repository"))
        .collect();
    let views: Vec<&Value> = navigation
        .iter()
        .filter(|entry| entry["kind"] == json!("board-view"))
        .collect();
    assert_eq!(planning.len(), 1, "{body}");
    assert_eq!(planning[0]["editable"], json!(true));
    assert_eq!(planning[0]["sourceId"], json!("src-a"));
    assert_eq!(code.len(), 2);
    assert!(code.iter().all(|entry| entry["editable"] == json!(false)));
    assert_eq!(views.len(), 1);
    assert_eq!(views[0]["editable"], json!(false));
    // Only planning sources appear as providers; views/code repos never do.
    assert_eq!(body["providers"].as_array().expect("providers").len(), 2);
    assert!(!text.contains("second-truth"));

    let a_bytes = fs::read(&fixture_a.task_path).expect("a bytes");
    let b_bytes = fs::read(&fixture_b.task_path).expect("b bytes");
    for target in ["main-board", "boards", "home"] {
        let (status, _) = http_json(
            app.clone(),
            "PATCH",
            Some("alice"),
            &format!("/sources/acme/{target}/items/HDB-1"),
            Some(json!({
                "title": "Should not edit a view",
                "expectedRevision": {
                    "kind": "git-sha",
                    "value": "0123456789abcdef0123456789abcdef01234567",
                    "gitRef": "HEAD"
                }
            })),
        )
        .await;
        assert!(
            status == StatusCode::NOT_FOUND || status == StatusCode::FORBIDDEN,
            "target {target} must not be editable: {status}"
        );
    }
    assert_eq!(
        fs::read(&fixture_a.task_path).expect("a bytes after"),
        a_bytes
    );
    assert_eq!(
        fs::read(&fixture_b.task_path).expect("b bytes after"),
        b_bytes
    );
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ac6_response_preserves_per_source_revision_kinds_and_no_atomic_snapshot() {
    let registry = registry_with_sources_ab_and_project().await;
    let adapter = Arc::new(TestAdapter::new());
    let git_rev = SourceRevision::git_sha("0123456789abcdef0123456789abcdef01234567", "HEAD")
        .expect("git rev");
    let provider_rev = SourceRevision::provider_generation("jira", "gen-9").expect("provider rev");
    adapter.insert(
        &source_hrn("src-a"),
        snapshot("src-a", git_rev.clone(), &[("HDB-1", "Owner task")]),
    );
    adapter.insert(
        &source_hrn("src-b"),
        snapshot("src-b", provider_rev.clone(), &[("HDB-1", "Provider task")]),
    );
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY),
        registry.service.clone(),
        adapter.clone(),
    ));
    let app = app(registry.service.clone(), federation.clone());

    let (status, text) = http_json(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = parse(&text);
    assert_eq!(body["atomicSnapshot"], json!(false));
    assert!(body.get("snapshot").is_none(), "{body}");
    assert!(body.get("revision").is_none(), "{body}");
    let git_revision = provider_revision(&body, "src-a");
    let provider_generation = provider_revision(&body, "src-b");
    assert_eq!(git_revision["kind"], json!("git-sha"));
    assert_eq!(git_revision["value"], json!(git_rev.value()));
    assert_eq!(git_revision["gitRef"], json!("HEAD"));
    assert_eq!(provider_generation["kind"], json!("provider-generation"));
    assert_eq!(provider_generation["provider"], json!("jira"));
    assert_eq!(provider_generation["value"], json!("gen-9"));
    assert!(provider_generation.get("gitRef").is_none());
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 2);
    let git_item = items
        .iter()
        .find(|item| item["sourceId"] == json!("src-a"))
        .expect("git item");
    let provider_item = items
        .iter()
        .find(|item| item["sourceId"] == json!("src-b"))
        .expect("provider item");
    assert_eq!(git_item["revision"]["kind"], json!("git-sha"));
    assert_eq!(
        provider_item["revision"]["kind"],
        json!("provider-generation")
    );
    assert_ne!(git_item["globalId"], provider_item["globalId"]);
    assert_eq!(
        provider_item["externalReferences"][0]["ownerProduct"],
        json!("artifacts")
    );
    assert_eq!(
        provider_item["externalReferences"][0]["contract"],
        json!("artifacts.reference@1")
    );

    // Provider-backed federated source never accepts edits.
    let (status, text) = http_json(
        app.clone(),
        "PATCH",
        Some("alice"),
        "/sources/acme/src-b/items/HDB-1",
        Some(json!({
            "title": "No write to federated source",
            "expectedRevision": {
                "kind": "provider-generation",
                "provider": "jira",
                "value": "gen-9"
            }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    assert_eq!(parse(&text)["error"], json!("not_editable"));
    assert_eq!(adapter.writes.load(Ordering::SeqCst), 0);

    assert!(adapter.reads.load(Ordering::SeqCst) >= 2);
    assert_eq!(adapter.writes.load(Ordering::SeqCst), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn ac1_federation_read_excludes_symlinked_tasks_dir_outside_root() {
    let root = scratch("conf-read");
    let fixture_a = git_project(&root.join("a"), "Alpha", "HDB", &[("HDB-1", "InsideProbe")]);
    let fixture_b = git_project(&root.join("b"), "Beta", "HDB", &[("HDB-1", "Beta one")]);
    // An in-root archived item must stay useful when the active
    // tasks directory escapes the source root.
    fs::write(
        fixture_a
            .root
            .join("backlog/archive/tasks/hdb-2 - ArchivedInsideProbe.md"),
        task_markdown("HDB-2", "ArchivedInsideProbe"),
    )
    .expect("archived task");
    let outside = scratch("conf-read-out");
    fs::write(
        outside.join("hdb-1 - OutsideMarkerProbe.md"),
        task_markdown("HDB-1", "OutsideMarkerProbe"),
    )
    .expect("outside task");
    fs::remove_dir_all(fixture_a.root.join("backlog/tasks")).expect("remove tasks dir");
    std::os::unix::fs::symlink(&outside, fixture_a.root.join("backlog/tasks"))
        .expect("symlink tasks dir outside");

    let registry = registry_with_two_git_sources(&fixture_a, &fixture_b).await;
    let adapter = Arc::new(LocalGitSourceAdapter::new());
    adapter.insert(&source_hrn("src-a"), &fixture_a.root);
    adapter.insert(&source_hrn("src-b"), &fixture_b.root);
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY),
        registry.service.clone(),
        adapter,
    ));
    let app = app(registry.service.clone(), federation);

    for (method, uri) in [
        ("GET", "/projects/acme/proj/federation"),
        ("POST", "/projects/acme/proj/federation/rebuild"),
    ] {
        let (status, text) = http_json(app.clone(), method, Some("alice"), uri, None).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        assert!(
            !text.contains("OutsideMarkerProbe"),
            "unconfined outside task must not be served: {text}"
        );
        let body = parse(&text);
        let items = body["items"].as_array().expect("items");
        let src_a: Vec<&Value> = items
            .iter()
            .filter(|item| item["sourceId"] == json!("src-a"))
            .collect();
        assert!(
            src_a
                .iter()
                .any(|item| item["title"] == json!("ArchivedInsideProbe")),
            "in-root archived item must stay served: {body}"
        );
        assert!(
            !src_a.iter().any(|item| item["visibleId"] == json!("HDB-1")),
            "outside HDB-1 must be absent for src-a: {body}"
        );
    }
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&outside);
}

#[cfg(unix)]
#[tokio::test]
async fn ac1_federation_read_serves_valid_task_through_in_root_symlinked_tasks_dir() {
    let root = scratch("conf-inside-link");
    let fixture_a = git_project(&root.join("a"), "Alpha", "HDB", &[("HDB-1", "InsideProbe")]);
    let fixture_b = git_project(&root.join("b"), "Beta", "HDB", &[("HDB-1", "Beta one")]);
    // Legitimate case: the tasks directory is a symlink whose
    // target stays inside the source root, and it holds a real
    // subdir symlink to another in-root subdir. The canonical
    // criterion accepts the in-root task; the flat task loader
    // ignores the subdir entry itself.
    let real_tasks = fixture_a.root.join("backlog/real-tasks");
    fs::create_dir_all(real_tasks.join("sub")).expect("real subdir");
    fs::write(
        real_tasks.join("hdb-1 - ValidInsideLinkTitle.md"),
        task_markdown("HDB-1", "ValidInsideLinkTitle"),
    )
    .expect("valid task in linked dir");
    std::os::unix::fs::symlink(real_tasks.join("sub"), real_tasks.join("linked-sub"))
        .expect("in-root subdir link");
    fs::remove_dir_all(fixture_a.root.join("backlog/tasks")).expect("remove tasks dir");
    std::os::unix::fs::symlink(&real_tasks, fixture_a.root.join("backlog/tasks"))
        .expect("symlink tasks dir inside root");

    let registry = registry_with_two_git_sources(&fixture_a, &fixture_b).await;
    let adapter = Arc::new(LocalGitSourceAdapter::new());
    adapter.insert(&source_hrn("src-a"), &fixture_a.root);
    adapter.insert(&source_hrn("src-b"), &fixture_b.root);
    let federation = Arc::new(FederationService::new(
        authorizer(POLICY),
        registry.service.clone(),
        adapter,
    ));
    let app = app(registry.service.clone(), federation);

    let (status, text) = http_json(
        app,
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let body = parse(&text);
    let items = body["items"].as_array().expect("items");
    assert!(
        items.iter().any(|item| {
            item["sourceId"] == json!("src-a")
                && item["visibleId"] == json!("HDB-1")
                && item["title"] == json!("ValidInsideLinkTitle")
        }),
        "valid in-root task through linked tasks dir must be served: {body}"
    );
    let _ = fs::remove_dir_all(&root);
}
