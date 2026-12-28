//! Hosted corpus tests: tenant isolation over the corpus,
//! policy schema and bundle diagnostics, plus the MCP/HTTP
//! hosted surfaces sharing the same per-identity filter.

use super::*;

#[tokio::test]
async fn ac1_two_tenants_same_id_title_query_search_counts_facets_isolated() {
    let fixture = fixture().await;
    let (alice, acme) = acme_scope(&fixture, "alice").await;
    let carol = context_for("carol").await;
    let other = fixture
        .service
        .scope_for_source(&carol, &source_hrn("other", "src-main"))
        .expect("other scope");

    let alice_hits = fixture
        .service
        .search(
            &alice,
            &acme,
            "Alpha",
            SearchTypes::default(),
            &TaskFilterOptions::default(),
            None,
        )
        .expect("alice search");
    let alice_text = format!("{alice_hits:?}");
    assert!(alice_text.contains("HDB-1"), "{alice_text}");
    assert!(alice_text.contains("acme alpha body"), "{alice_text}");
    assert!(!alice_text.contains("other alpha"), "{alice_text}");
    assert!(!alice_text.contains("Beta hidden"), "{alice_text}");
    assert!(!alice_text.contains("hidden document body"), "{alice_text}");

    let carol_hits = fixture
        .service
        .search(
            &carol,
            &other,
            "Alpha",
            SearchTypes::default(),
            &TaskFilterOptions::default(),
            None,
        )
        .expect("carol search");
    let carol_text = format!("{carol_hits:?}");
    assert!(carol_text.contains("other alpha body"), "{carol_text}");
    assert!(!carol_text.contains("acme alpha"), "{carol_text}");
    assert!(!carol_text.contains("Gamma"), "{carol_text}");

    let beta = fixture
        .service
        .search(
            &alice,
            &acme,
            "Beta",
            SearchTypes::default(),
            &TaskFilterOptions::default(),
            None,
        )
        .expect("beta search");
    assert!(beta.is_empty(), "withheld Beta must not surface: {beta:?}");

    let counts = fixture.service.counts(&alice, &acme).expect("counts");
    assert_eq!(counts.total_tasks, 2, "visible: HDB-1 and HDB-3");
    assert_eq!(counts.by_status.get("To Do"), Some(&2));
    assert_eq!(counts.by_priority.get("High"), Some(&1));
    assert_eq!(counts.withheld.tasks, 4);
    assert_eq!(counts.withheld.documents, 1);
    assert_eq!(counts.withheld.decisions, 1);
    assert!(!format!("{counts:?}").contains("Beta"));

    // Bob has source read but no task permits: zero tasks, facets unmoved.
    let (bob, bob_scope) = acme_scope(&fixture, "bob").await;
    let bob_counts = fixture
        .service
        .counts(&bob, &bob_scope)
        .expect("bob counts");
    assert_eq!(bob_counts.total_tasks, 0);
    assert_eq!(bob_counts.by_status.get("To Do"), None);
    assert_eq!(bob_counts.withheld.tasks, 6);
}

#[tokio::test]
async fn ac5_hidden_dependency_never_resolved_nor_leaked() {
    let fixture = fixture().await;
    let (alice, acme_scope) = acme_scope(&fixture, "alice").await;
    let visible = fixture
        .service
        .list_tasks(&alice, &acme_scope)
        .expect("visible tasks");
    let (hdb1, readiness) = visible
        .iter()
        .find(|(task, _)| task.id == "HDB-1")
        .expect("HDB-1 visible");
    assert!(
        !readiness.is_ready,
        "hidden dep must not resolve: {readiness:?}"
    );
    assert!(readiness.is_blocked);
    assert_eq!(readiness.hidden_or_missing_count, 1);
    assert!(readiness.visible_blocking.is_empty());
    assert!(
        !readiness.explanation.contains("HDB-9"),
        "{}",
        readiness.explanation
    );
    assert!(
        !readiness.explanation.contains("Hidden dependency"),
        "{}",
        readiness.explanation
    );

    // Control: with HDB-9 visible and Done, the same task is ready.
    let mut widened: Vec<Task> = visible.iter().map(|(task, _)| task.clone()).collect();
    widened.push(task("HDB-9", "Hidden dependency title", "Done", "dep body"));
    let control = hosted_readiness(hdb1, &widened, &config());
    assert!(control.is_ready, "{control:?}");
}

#[tokio::test]
async fn ac6_schema_trusted_attributes_and_negative_grants() {
    assert!(BOARDS_SCHEMA.entity_types.contains(&"Boards::Project"));
    assert!(BOARDS_SCHEMA
        .entity_types
        .contains(&"Boards::BacklogSource"));
    assert!(BOARDS_SCHEMA.entity_types.contains(&"Boards::WorkItem"));
    assert!(BOARDS_SCHEMA.actions.contains(&"ReadWorkItem"));
    assert!(BOARDS_SCHEMA.actions.contains(&"ReadSource"));
    assert!(BOARDS_SCHEMA.actions.contains(&"ReadProject"));
    assert_eq!(
        BOARDS_SCHEMA.principal_types,
        &["Iam::User", "Iam::ServiceAccount"]
    );

    let fixture = fixture().await;
    let (alice, acme) = acme_scope(&fixture, "alice").await;
    let authorizer = fixture.service.authorizer();

    // ServiceAccount principals decide like users (AC6).
    let (svc, svc_scope) = acme_scope(&fixture, "service-ingest").await;
    assert!(authorizer.can_read_task(&svc, &svc_scope, "HDB-1"));

    // Trusted project wins over task text: in src-spoof the trusted
    // project is proj-other, so the proj-main policy condition fails
    // even though the task text claims proj-main.
    let spoof_scope = fixture
        .service
        .scope_for_source(&alice, &source_hrn("acme", "src-spoof"))
        .expect("spoof scope");
    assert!(!authorizer.can_read_task(&alice, &spoof_scope, "HDB-3"));
    assert!(authorizer.can_read_task(&alice, &acme, "HDB-3"));

    // Assignee, parent and dependency relations grant nothing.
    assert!(!authorizer.can_read_task(&alice, &acme, "HDB-4"));
    assert!(!authorizer.can_read_task(&alice, &acme, "HDB-5"));

    // Cross-account scope use is denied before evaluation.
    let carol = context_for("carol").await;
    assert!(!authorizer.can_read_task(&carol, &acme, "HDB-1"));
}

#[tokio::test]
async fn ac7_bundle_diagnostic_no_policy_content_and_action_conversion() {
    let draft = PolicyBundleDraft::new("rev-marker", Some("acme".to_string()), POLICY_REV1);
    let draft_diag = draft.diagnostic();
    assert_eq!(draft_diag.state, BundleState::Draft);
    assert_eq!(draft_diag.revision, "rev-marker");

    let bundle = draft.publish().expect("publish");
    let diag = bundle.diagnostic();
    assert_eq!(diag.state, BundleState::Effective);
    assert_eq!(diag.policy_count, 13);
    let rendered = diag.to_json().to_string();
    assert!(rendered.contains("rev-marker"));
    assert!(rendered.contains("boards-authz-1"));
    assert!(!rendered.contains("SECRET-MARKER"), "{rendered}");
    assert!(!rendered.contains("permit("), "{rendered}");

    let bad =
        PolicyBundleDraft::with_schema_version("rev-x", "nope-1", None, POLICY_REV1).publish();
    assert_eq!(bad.err(), Some(HostedError::InvalidBundle));
    let empty_rev = PolicyBundleDraft::new("  ", None, POLICY_REV1).publish();
    assert_eq!(empty_rev.err(), Some(HostedError::InvalidBundle));

    let hrn_action = HrnActionId::new("boards", "ReadWorkItem").expect("hrn action");
    let authz_action = hrn_action_to_authz(&hrn_action).expect("conversion");
    assert_eq!(
        authz_action.to_cedar_uid(),
        "Boards::Action::\"ReadWorkItem\""
    );
    let back = authz_action_to_hrn(&authz_action).expect("roundtrip");
    assert_eq!(back.service(), "boards");
    assert_eq!(back.name(), "ReadWorkItem");
    assert_eq!(
        boards_action("ReadSource")
            .expect("boards action")
            .service(),
        "boards"
    );
    assert_eq!(
        boards_action("NoSuchActionAnywhere"),
        Err(HostedError::InvalidAction)
    );
}

#[tokio::test]
async fn ac2_mcp_hosted_entry_shares_filter() {
    let fixture = fixture().await;
    let auth = TestAuthenticator;
    let call = HostedToolCall {
        source_hrn: "hrn:hodei:boards:global:acme:BacklogSource/src-main".to_string(),
        name: "task_search".to_string(),
        arguments: serde_json::json!({"query": "Alpha"}),
    };
    let result = call_hosted_tool(&auth, &Credentials::bearer("alice"), &fixture.service, call)
        .await
        .expect("alice mcp search");
    let rendered = result.to_string();
    assert!(rendered.contains("HDB-1"), "{rendered}");
    assert!(!rendered.contains("HDB-2"), "{rendered}");

    // Cross-tenant source reference resolves to uniform NotFound.
    let carol_call = HostedToolCall {
        source_hrn: "hrn:hodei:boards:global:acme:BacklogSource/src-main".to_string(),
        name: "task_search".to_string(),
        arguments: serde_json::json!({"query": "Alpha"}),
    };
    let denied = call_hosted_tool(
        &auth,
        &Credentials::bearer("carol"),
        &fixture.service,
        carol_call,
    )
    .await;
    assert_eq!(
        denied.err(),
        Some(HostedToolError::Hosted(HostedError::NotFound))
    );

    // Bob may not read the task through MCP either.
    let bob_call = HostedToolCall {
        source_hrn: "hrn:hodei:boards:global:acme:BacklogSource/src-main".to_string(),
        name: "get_task".to_string(),
        arguments: serde_json::json!({"taskId": "HDB-1"}),
    };
    let bob_denied = call_hosted_tool(
        &auth,
        &Credentials::bearer("bob"),
        &fixture.service,
        bob_call,
    )
    .await;
    assert_eq!(
        bob_denied.err(),
        Some(HostedToolError::Hosted(HostedError::NotFound))
    );
}

fn http_app(fixture: &Fixture) -> axum::Router {
    let dummy =
        CedarAuthorizer::from_policies_unchecked("", Entities::empty(), Arc::new(HrnCedarMapper))
            .expect("dummy authorizer");
    let state = HttpState::new(
        Arc::new(TestAuthenticator),
        Arc::new(dummy),
        fixture.registry.clone(),
    )
    .with_hosted_service(fixture.service.clone())
    .with_hosted_project(fixture_project());
    http_router(state)
}

async fn http_call(app: axum::Router, token: Option<&str>, uri: &str) -> (StatusCode, String) {
    let mut builder = Request::builder().method("GET").uri(uri);
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).to_string())
}

#[tokio::test]
async fn ac1_http_hosted_surfaces_never_cross_tenants() {
    let fixture = fixture().await;
    let app = http_app(&fixture);

    let (status, body) =
        http_call(app.clone(), Some("alice"), "/sources/acme/src-main/tasks").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("HDB-1"), "{body}");
    assert!(!body.contains("Beta hidden"), "{body}");
    assert!(!body.contains("other alpha"), "{body}");
    assert!(!body.contains("HDB-9"), "{body}");

    let (status, body) =
        http_call(app.clone(), Some("carol"), "/sources/other/src-main/tasks").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("other alpha"), "{body}");
    assert!(!body.contains("acme alpha"), "{body}");
    assert!(!body.contains("Gamma"), "{body}");

    // Cross-account collection access never reaches the handler.
    let (status, body) =
        http_call(app.clone(), Some("carol"), "/sources/acme/src-main/tasks").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!body.contains("Alpha"), "{body}");

    let (status, body) = http_call(
        app.clone(),
        Some("alice"),
        "/sources/acme/src-main/search?q=Alpha",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("acme alpha"), "{body}");
    assert!(!body.contains("other alpha"), "{body}");

    let (status, body) = http_call(
        app.clone(),
        Some("alice"),
        "/sources/acme/src-main/search?q=Beta",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("Beta"), "{body}");

    let (status, body) = http_call(app.clone(), Some("alice"), "/work-items/acme/HDB-1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("acme alpha"), "{body}");

    let (status, _) = http_call(app.clone(), Some("bob"), "/work-items/acme/HDB-1").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) =
        http_call(app.clone(), Some("alice"), "/sources/acme/src-main/export").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("\"coverage\""), "{body}");
    assert!(!body.contains("Beta hidden"), "{body}");
    assert!(!body.contains("HDB-2"), "{body}");

    let (status, body) = http_call(
        app.clone(),
        Some("alice"),
        "/sources/acme/src-main/diagnostics",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("rev1"), "{body}");
    assert!(!body.contains("SECRET-MARKER"), "{body}");
    assert!(!body.contains("permit("), "{body}");

    let (status, body) =
        http_call(app.clone(), Some("alice"), "/sources/acme/src-main/events").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("nextCursor"), "{body}");

    let (status, _) = http_call(app, None, "/sources/acme/src-main/tasks").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn mcp_hosted_get_task_scrubs_hidden_dependencies() {
    let fixture = fixture().await;
    let auth = TestAuthenticator;
    let call = HostedToolCall {
        source_hrn: "hrn:hodei:boards:global:acme:BacklogSource/src-main".to_string(),
        name: "get_task".to_string(),
        arguments: serde_json::json!({"taskId": "HDB-1"}),
    };
    let result = call_hosted_tool(&auth, &Credentials::bearer("alice"), &fixture.service, call)
        .await
        .expect("alice get_task");
    let rendered = result.to_string();
    assert!(rendered.contains("HDB-1"), "{rendered}");
    assert!(!rendered.contains("HDB-9"), "{rendered}");
    assert!(!rendered.contains("Hidden dependency"), "{rendered}");
    assert_eq!(result["dependencies"], serde_json::json!([]), "{rendered}");

    // task_search returns hits only, but they must stay filtered too.
    let call = HostedToolCall {
        source_hrn: "hrn:hodei:boards:global:acme:BacklogSource/src-main".to_string(),
        name: "task_search".to_string(),
        arguments: serde_json::json!({"query": "Alpha"}),
    };
    let result = call_hosted_tool(&auth, &Credentials::bearer("alice"), &fixture.service, call)
        .await
        .expect("alice task_search");
    let rendered = result.to_string();
    assert!(!rendered.contains("HDB-9"), "{rendered}");
    assert!(!rendered.contains("dependencies"), "{rendered}");
}
