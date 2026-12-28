//! Federation mutation contract tests: owner edits, overwrite
//! conflicts, mutation route authorization and symlink edit refusal.

use super::*;

#[tokio::test]
async fn ac1_two_sources_same_visible_id_have_distinct_global_ids_and_owner_edit_only_touches_owner(
) {
    let root = scratch("ac1");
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
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 2, "{body}");
    let global_ids: Vec<&str> = items
        .iter()
        .map(|item| item["globalId"].as_str().expect("globalId"))
        .collect();
    assert_ne!(global_ids[0], global_ids[1]);
    assert!(global_ids.iter().all(|id| id.contains("HDB-1")));
    let source_ids: Vec<&str> = items
        .iter()
        .map(|item| item["sourceId"].as_str().expect("sourceId"))
        .collect();
    assert!(source_ids.contains(&"src-a"));
    assert!(source_ids.contains(&"src-b"));
    assert_eq!(body["atomicSnapshot"], json!(false));

    let expected_a = provider_revision(&body, "src-a").clone();
    let b_bytes = fs::read(&fixture_b.task_path).expect("b bytes");
    let b_head = git_head(&fixture_b.root);
    let a_head = git_head(&fixture_a.root);
    assert_eq!(expected_a["value"], json!(a_head));

    let (status, text) = http_json(
        app.clone(),
        "PATCH",
        Some("alice"),
        "/sources/acme/src-a/items/HDB-1",
        Some(json!({
            "title": "Alpha edited",
            "expectedRevision": expected_a,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let mutation = parse(&text);
    assert_eq!(mutation["sourceId"], json!("src-a"));
    assert_ne!(mutation["revision"]["value"], json!(a_head));

    let a_content =
        fs::read_to_string(find_task_file(&fixture_a.root, "HDB-1")).expect("a content");
    assert!(a_content.contains("title: Alpha edited"), "{a_content}");
    assert_eq!(
        fs::read(&fixture_b.task_path).expect("b bytes after"),
        b_bytes,
        "editing src-a must not touch src-b file"
    );
    assert_eq!(git_head(&fixture_b.root), b_head, "src-b ref must not move");
    assert_eq!(
        git_head(&fixture_a.root),
        mutation["revision"]["value"].as_str().expect("new sha")
    );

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
    let titles: Vec<&str> = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["title"].as_str().expect("title"))
        .collect();
    assert!(titles.contains(&"Alpha edited"), "{body}");
    assert!(titles.contains(&"Beta one"), "{body}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ac3_external_change_invalidates_index_and_advanced_ref_conflicts_before_overwrite() {
    let root = scratch("ac3");
    let fixture_a = git_project(&root.join("a"), "Alpha", "HDB", &[("HDB-1", "Original")]);
    let fixture_b = git_project(&root.join("b"), "Beta", "HDB", &[("HDB-1", "Stable")]);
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

    let (status, first_text) = http_json(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first_text}");
    let first = parse(&first_text);
    let old_revision = provider_revision(&first, "src-a").clone();

    let (status, second_text) = http_json(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second_text}");
    let second = parse(&second_text);
    let provider_a = second["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|provider| provider["sourceId"] == json!("src-a"))
        .expect("provider a");
    assert_eq!(provider_a["indexState"], json!("cached"));

    // External human commit invalidates the index and is incorporated.
    commit_external_edit(&fixture_a.root, &fixture_a.task_path, "Human edit");
    let (status, third_text) = http_json(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{third_text}");
    let third = parse(&third_text);
    let item_a = third["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["sourceId"] == json!("src-a"))
        .expect("item a");
    assert_eq!(item_a["title"], json!("Human edit"), "{third}");
    let provider_a = third["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|provider| provider["sourceId"] == json!("src-a"))
        .expect("provider a");
    assert_eq!(provider_a["indexState"], json!("rebuilt"));
    let human_head = git_head(&fixture_a.root);
    assert_ne!(old_revision["value"], json!(human_head));

    // A stale expected revision is a recoverable conflict before overwrite.
    let (status, conflict_text) = http_json(
        app.clone(),
        "PATCH",
        Some("alice"),
        "/sources/acme/src-a/items/HDB-1",
        Some(json!({
            "title": "Would overwrite",
            "expectedRevision": old_revision,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict_text}");
    let conflict = parse(&conflict_text);
    assert_eq!(conflict["error"], json!("ref_conflict"));
    assert_eq!(conflict["recoverable"], json!(true));
    let after_conflict =
        fs::read_to_string(find_task_file(&fixture_a.root, "HDB-1")).expect("content");
    assert!(
        after_conflict.contains("title: Human edit"),
        "{after_conflict}"
    );
    assert_eq!(git_head(&fixture_a.root), human_head);

    // Retrying with the refreshed revision advances the owner ref.
    let current_revision = provider_revision(&third, "src-a").clone();
    let (status, retry_text) = http_json(
        app.clone(),
        "PATCH",
        Some("alice"),
        "/sources/acme/src-a/items/HDB-1",
        Some(json!({
            "title": "Human edit plus",
            "expectedRevision": current_revision,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retry_text}");
    let retry = parse(&retry_text);
    assert_ne!(retry["revision"]["value"], json!(human_head));
    let retry_revision = retry["revision"].clone();
    let retry_file_revision = retry["fileRevision"].clone();
    assert!(retry_file_revision.is_string(), "{retry}");
    let final_path = find_task_file(&fixture_a.root, "HDB-1");
    let final_content = fs::read_to_string(&final_path).expect("content");
    assert!(
        final_content.contains("title: Human edit plus"),
        "{final_content}"
    );

    // An uncommitted external edit also invalidates the derived index.
    let uncommitted = fs::read_to_string(&final_path)
        .expect("content")
        .replace("title: Human edit plus", "title: Uncommitted human");
    fs::write(&final_path, uncommitted).expect("uncommitted edit");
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
    let item_a = body["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["sourceId"] == json!("src-a"))
        .expect("item a");
    assert_eq!(item_a["title"], json!("Uncommitted human"));
    let fresh_file_revision = item_a["fileRevision"]
        .as_str()
        .expect("fresh file revision")
        .to_string();
    assert_ne!(
        item_a["fileRevision"], retry_file_revision,
        "uncommitted human edit must change the observed file revision"
    );

    // A caller holding the pre-edit file revision gets a recoverable conflict
    // before overwriting the uncommitted human edit.
    let retry_head = git_head(&fixture_a.root);
    let (status, stale_text) = http_json(
        app.clone(),
        "PATCH",
        Some("alice"),
        "/sources/acme/src-a/items/HDB-1",
        Some(json!({
            "title": "Would overwrite human",
            "expectedRevision": retry_revision,
            "expectedFileRevision": retry_file_revision,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale_text}");
    let stale = parse(&stale_text);
    assert_eq!(stale["error"], json!("stale_file_revision"));
    assert_eq!(stale["recoverable"], json!(true));
    let preserved_path = find_task_file(&fixture_a.root, "HDB-1");
    let preserved = fs::read_to_string(&preserved_path).expect("content after stale conflict");
    assert!(
        preserved.contains("title: Uncommitted human"),
        "{preserved}"
    );
    assert_eq!(git_head(&fixture_a.root), retry_head);

    // Retrying with the refreshed file revision commits the human content
    // together with the requested change.
    let (status, retry_ok_text) = http_json(
        app,
        "PATCH",
        Some("alice"),
        "/sources/acme/src-a/items/HDB-1",
        Some(json!({
            "title": "Uncommitted human plus",
            "expectedRevision": retry_revision,
            "expectedFileRevision": fresh_file_revision,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{retry_ok_text}");
    let retry_ok = parse(&retry_ok_text);
    assert!(retry_ok["fileRevision"].is_string(), "{retry_ok}");
    let committed = fs::read_to_string(find_task_file(&fixture_a.root, "HDB-1"))
        .expect("content after refreshed edit");
    assert!(
        committed.contains("title: Uncommitted human plus"),
        "{committed}"
    );
    assert!(committed.contains("## Description"), "{committed}");
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn federation_routes_enforce_path_authorization_and_fail_closed() {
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
        snapshot("src-b", provider_rev, &[("JIRA-1", "Beta task")]),
    );
    let read_only = app(
        registry.service.clone(),
        Arc::new(FederationService::new(
            authorizer(POLICY_READ_ONLY),
            registry.service.clone(),
            adapter.clone(),
        )),
    );

    // Missing or foreign principals fail closed on every federation route.
    let (status, _) = http_json(
        read_only.clone(),
        "GET",
        None,
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = http_json(
        read_only.clone(),
        "POST",
        None,
        "/projects/acme/proj/federation/rebuild",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = http_json(read_only.clone(), "PATCH", None, "/sources/acme/src-a/items/HDB-1", Some(json!({"title": "x", "expectedRevision": {"kind": "git-sha", "value": "0123456789abcdef0123456789abcdef01234567", "gitRef": "HEAD"}}))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = http_json(
        read_only.clone(),
        "GET",
        Some("carol"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = http_json(
        read_only.clone(),
        "GET",
        Some("alice"),
        "/projects/other/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A read-only principal can query but cannot rebuild or edit.
    let (status, text) = http_json(
        read_only.clone(),
        "GET",
        Some("alice"),
        "/projects/acme/proj/federation",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let (status, _) = http_json(
        read_only.clone(),
        "POST",
        Some("alice"),
        "/projects/acme/proj/federation/rebuild",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = http_json(read_only, "PATCH", Some("alice"), "/sources/acme/src-a/items/HDB-1", Some(json!({"title": "x", "expectedRevision": {"kind": "git-sha", "value": "0123456789abcdef0123456789abcdef01234567", "gitRef": "HEAD"}}))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // WriteSource without WriteWorkItem reaches the use case, which denies
    // without revealing whether the item exists and without any effect.
    let no_task = app(
        registry.service.clone(),
        Arc::new(FederationService::new(
            authorizer(POLICY_WRITE_SOURCE_NO_TASK),
            registry.service,
            adapter.clone(),
        )),
    );
    let (status, text) = http_json(no_task, "PATCH", Some("alice"), "/sources/acme/src-a/items/HDB-1", Some(json!({"title": "x", "expectedRevision": {"kind": "git-sha", "value": "0123456789abcdef0123456789abcdef01234567", "gitRef": "HEAD"}}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{text}");
    assert_eq!(parse(&text)["error"], json!("not_found"));
    assert_eq!(adapter.writes.load(Ordering::SeqCst), 0);
}

#[cfg(unix)]
#[tokio::test]
async fn ac1_federation_edit_refuses_symlinked_task_file_outside_root_without_writing() {
    let root = scratch("conf-write");
    let fixture_a = git_project(&root.join("a"), "Alpha", "HDB", &[("HDB-1", "InsideProbe")]);
    let fixture_b = git_project(&root.join("b"), "Beta", "HDB", &[("HDB-1", "Beta one")]);
    let outside_file = root.join("outside-target.md");
    let outside_bytes = fs::read(&fixture_a.task_path).expect("task bytes");
    fs::write(&outside_file, &outside_bytes).expect("outside file");
    let outside_hash = sha256_hex(&outside_bytes);
    fs::remove_file(&fixture_a.task_path).expect("remove task file");
    std::os::unix::fs::symlink(&outside_file, &fixture_a.task_path)
        .expect("symlink task file outside");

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

    let head = git_head(&fixture_a.root);
    let (status, text) = http_json(
        app,
        "PATCH",
        Some("alice"),
        "/sources/acme/src-a/items/HDB-1",
        Some(json!({
            "title": "PwnedOutsideProbe",
            "expectedRevision": {"kind": "git-sha", "value": head, "gitRef": "HEAD"},
            "expectedFileRevision": outside_hash,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{text}");
    assert_eq!(parse(&text)["error"], json!("not_found"));
    assert!(
        !text.contains(&outside_file.display().to_string()),
        "response must not leak server paths: {text}"
    );
    assert!(
        !text.contains(&fixture_a.root.display().to_string()),
        "response must not leak server paths: {text}"
    );
    let after_bytes = fs::read(&outside_file).expect("outside bytes after");
    assert_eq!(
        sha256_hex(&after_bytes),
        outside_hash,
        "outside file must be untouched"
    );
    assert!(
        !String::from_utf8_lossy(&after_bytes).contains("PwnedOutsideProbe"),
        "outside file must not be rewritten"
    );
    assert_eq!(
        git_head(&fixture_a.root),
        head,
        "refused edit must not move the owner ref"
    );
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn incomplete_index_then_owner_edit_keeps_partial_coverage_and_rebuilds_owner() {
    let root = scratch("hdb170");
    let fixture_a = git_project(&root.join("a"), "Alpha", "HDB", &[("HDB-1", "Alpha one")]);
    let fixture_b = git_project(&root.join("b"), "Beta", "HDB", &[("HDB-1", "Beta one")]);
    let registry = registry_with_two_git_sources(&fixture_a, &fixture_b).await;
    let adapter = Arc::new(LocalGitSourceAdapter::new());
    adapter.insert(&source_hrn("src-a"), &fixture_a.root);
    adapter.insert(&source_hrn("src-b"), &fixture_b.root);
    // src-b is deliberately not authorized: the index stays incomplete
    // (partial coverage, redacted provider) while src-a stays editable.
    let policy = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
"#;
    let federation = Arc::new(FederationService::new(
        authorizer(policy),
        registry.service.clone(),
        adapter,
    ));
    let alice = context_for("alice").await;
    let a_head = git_head(&fixture_a.root);
    let b_head = git_head(&fixture_b.root);
    let b_bytes = fs::read(&fixture_b.task_path).expect("b bytes");

    let first = federation.query(&alice, None, 1_000).expect("first query");
    assert!(!first.atomic_snapshot);
    assert_eq!(first.coverage_status, CoverageStatus::Partial);
    assert_eq!(first.failed_sources, 0);
    assert_eq!(first.withheld_sources, 1);
    assert_eq!(first.items.len(), 1);
    assert_eq!(first.items[0].source_id, "src-a");
    assert_eq!(first.items[0].visible_id, "HDB-1");
    assert_eq!(first.items[0].title, "Alpha one");
    assert_eq!(first.items[0].revision.value(), a_head.as_str());
    let observed_revision = first.items[0].revision.clone();
    let observed_file = first.items[0]
        .file_revision
        .clone()
        .expect("observed file revision");
    let provider_a = first
        .providers
        .iter()
        .find(|provider| provider.source_id.as_deref() == Some("src-a"))
        .expect("src-a provider");
    assert_eq!(provider_a.status.as_str(), "ok");
    assert_eq!(provider_a.index_state, IndexState::Rebuilt);
    let denied = first
        .providers
        .iter()
        .find(|provider| provider.source_id.is_none())
        .expect("redacted provider");
    assert_eq!(denied.status.as_str(), "permission-denied");
    assert_eq!(denied.index_state, IndexState::Unavailable);

    // The readable slice is cached even though coverage stays partial.
    let second = federation.query(&alice, None, 1_001).expect("cached query");
    assert_eq!(second.coverage_status, CoverageStatus::Partial);
    assert_eq!(second.items[0].title, "Alpha one");
    let provider_a = second
        .providers
        .iter()
        .find(|provider| provider.source_id.as_deref() == Some("src-a"))
        .expect("src-a provider");
    assert_eq!(provider_a.index_state, IndexState::Cached);

    // A stale owner revision conflicts before anything is overwritten.
    let stale = SourceRevision::git_sha("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "HEAD")
        .expect("stale revision");
    let stale_edit = federation.edit_item(
        &alice,
        FederatedEditRequest {
            source_hrn: source_hrn("src-a"),
            item_id: "HDB-1".to_string(),
            title: Some("Would overwrite".to_string()),
            status: None,
            expected_revision: stale,
            expected_file_revision: None,
        },
    );
    assert!(
        matches!(
            stale_edit,
            Err(FederationError::RefConflict {
                recoverable: true,
                ..
            })
        ),
        "{stale_edit:?}"
    );
    assert_eq!(git_head(&fixture_a.root), a_head);
    assert_eq!(git_head(&fixture_b.root), b_head);

    // An edit addressed to the withheld source is routed nowhere.
    let withheld_edit = federation.edit_item(
        &alice,
        FederatedEditRequest {
            source_hrn: source_hrn("src-b"),
            item_id: "HDB-1".to_string(),
            title: Some("Would touch beta".to_string()),
            status: None,
            expected_revision: observed_revision.clone(),
            expected_file_revision: None,
        },
    );
    assert!(
        matches!(withheld_edit, Err(FederationError::NotFound)),
        "{withheld_edit:?}"
    );
    assert_eq!(fs::read(&fixture_b.task_path).expect("b bytes"), b_bytes);
    assert_eq!(git_head(&fixture_b.root), b_head);

    // The owner edit succeeds and touches only the owner source.
    let mutation = federation
        .edit_item(
            &alice,
            FederatedEditRequest {
                source_hrn: source_hrn("src-a"),
                item_id: "HDB-1".to_string(),
                title: Some("Alpha edited".to_string()),
                status: None,
                expected_revision: observed_revision.clone(),
                expected_file_revision: Some(observed_file.clone()),
            },
        )
        .expect("owner edit");
    assert_eq!(mutation.source_id, "src-a");
    assert_eq!(mutation.global_id.visible_id(), "HDB-1");
    assert_ne!(mutation.revision, observed_revision);
    assert_eq!(
        mutation.commit.as_deref(),
        Some(mutation.revision.value()),
        "commit receipt is the new owner revision"
    );
    let new_file = mutation
        .file_revision
        .clone()
        .expect("edited file revision");
    assert_ne!(new_file, observed_file);
    assert_eq!(git_head(&fixture_a.root), mutation.revision.value());
    let a_content =
        fs::read_to_string(find_task_file(&fixture_a.root, "HDB-1")).expect("a content");
    assert!(a_content.contains("title: Alpha edited"), "{a_content}");
    assert_eq!(fs::read(&fixture_b.task_path).expect("b bytes"), b_bytes);
    assert_eq!(git_head(&fixture_b.root), b_head);

    // The owner entry was invalidated by the edit: the next query rebuilds
    // it with the new title and revision, still under partial coverage,
    // and the following one serves it from the cache again.
    let third = federation
        .query(&alice, None, 1_002)
        .expect("rebuilt query");
    assert_eq!(third.coverage_status, CoverageStatus::Partial);
    assert_eq!(third.withheld_sources, 1);
    assert_eq!(third.items.len(), 1);
    assert_eq!(third.items[0].title, "Alpha edited");
    assert_eq!(third.items[0].revision, mutation.revision);
    assert_eq!(
        third.items[0].file_revision.as_deref(),
        Some(new_file.as_str())
    );
    let provider_a = third
        .providers
        .iter()
        .find(|provider| provider.source_id.as_deref() == Some("src-a"))
        .expect("src-a provider");
    assert_eq!(provider_a.index_state, IndexState::Rebuilt);
    let fourth = federation
        .query(&alice, None, 1_003)
        .expect("recached query");
    assert_eq!(fourth.items[0].title, "Alpha edited");
    let provider_a = fourth
        .providers
        .iter()
        .find(|provider| provider.source_id.as_deref() == Some("src-a"))
        .expect("src-a provider");
    assert_eq!(provider_a.index_state, IndexState::Cached);
    let _ = fs::remove_dir_all(&root);
}
