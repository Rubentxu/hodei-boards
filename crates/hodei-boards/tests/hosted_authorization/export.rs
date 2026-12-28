//! Export tests: only authorized records are exported,
//! with anonymous coverage, and documentation entries are
//! scrubbed in the local MCP surface and in export.

use super::*;

#[tokio::test]
async fn ac4_export_only_authorized_with_anonymous_coverage() {
    let fixture = fixture().await;
    let (alice, acme) = acme_scope(&fixture, "alice").await;
    let corpus = acme_corpus();
    let export = hosted_export(
        fixture.service.authorizer().as_ref(),
        &alice,
        &acme,
        &fixture_project(),
        &corpus,
    );
    let rendered = export.snapshot.to_string();
    assert!(rendered.contains("HDB-1"), "{rendered}");
    assert!(rendered.contains("Alpha document"), "{rendered}");
    assert!(!rendered.contains("Beta hidden"), "{rendered}");
    assert!(!rendered.contains("HDB-2"), "{rendered}");
    assert!(!rendered.contains("HDB-9"), "{rendered}");
    assert!(!rendered.contains("Hidden dependency"), "{rendered}");
    assert!(!rendered.contains("Hidden document"), "{rendered}");
    assert!(!rendered.contains("Hidden decision"), "{rendered}");
    assert!(export.coverage.partial);
    assert_eq!(export.coverage.bundle_revision, "rev1");
    assert_eq!(export.coverage.withheld.tasks, 4);
    assert_eq!(export.coverage.withheld.documents, 1);
    assert_eq!(export.coverage.withheld.decisions, 1);
    assert_eq!(export.coverage.included.get("tasks"), Some(&2));

    // Bob reads the source but no record: empty sections, still partial.
    let (bob, bob_scope) = acme_scope(&fixture, "bob").await;
    let bob_export = hosted_export(
        fixture.service.authorizer().as_ref(),
        &bob,
        &bob_scope,
        &fixture_project(),
        &corpus,
    );
    let bob_rendered = bob_export.snapshot.to_string();
    assert!(!bob_rendered.contains("Alpha shared"), "{bob_rendered}");
    assert!(bob_export.coverage.partial);
    assert_eq!(bob_export.coverage.withheld.tasks, 6);
}

#[tokio::test]
async fn local_api_documentation_scrubbed_in_local_mcp_and_export() {
    // Local compat API: detail, list and search all wash
    // documentation entries naming withheld documents.
    let root = copy_fixture("documentation-scrub");
    let doc2 = root.join("backlog/docs/doc-2 - SecretDoc.md");
    std::fs::write(
        &doc2,
        "---\nid: doc-2\ntitle: SecretDoc\ntype: architecture\ncreated_date: '2026-01-01'\n---\n\nSECRET_DOC2_TEXT hidden content.\n",
    )
    .expect("doc2 fixture");
    let alpha = root.join("backlog/tasks/task-1 - Alpha.md");
    replace_in_file(
        &alpha,
        "  - docs/doc-1",
        "  - docs/doc-1\n  - docs/doc-2\n  - https://example.com/spec",
    );
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "documentation-v3");

    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/tasks/TASK-1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let detail: serde_json::Value = serde_json::from_str(&body).expect("detail json");
    assert_eq!(
        detail["documentation"],
        serde_json::json!(["docs/doc-1", "https://example.com/spec"]),
        "{body}"
    );
    assert!(!body.contains("doc-2"), "{body}");

    for uri in ["/api/tasks", "/api/search?query=Alpha"] {
        let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
        assert_eq!(status, StatusCode::OK, "{uri} -> {body}");
        assert!(!body.contains("doc-2"), "{uri} -> {body}");
        assert!(!body.contains("SECRET_DOC2"), "{uri} -> {body}");
    }

    // Mutation responses scrub the same fields (put and create).
    // Since fix3 a withheld dependency (TASK-12) is rejected as
    // missing rather than accepted and washed out (see
    // ac1_ac5_gated_reference_validation_has_no_existence_oracle),
    // so the successful-mutation scrub check uses the visible
    // TASK-10, readable under LOCAL_GATE_POLICY_V3, with its
    // back-edge to TASK-1 removed to avoid a visible-only cycle.
    replace_in_file(
        &root.join("backlog/tasks/task-10 - Gamma.md"),
        "dependencies:\n  - TASK-1",
        "dependencies: []",
    );
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V3, "documentation-v3-visible");
    let (status, body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":["TASK-10"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("TASK-10"), "{body}");
    assert!(!body.contains("TASK-12"), "{body}");
    assert!(!body.contains("doc-2"), "{body}");
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks",
        Some(r#"{"title":"Fresh Task","dependencies":["TASK-10"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(!body.contains("TASK-12"), "{body}");
    let _ = std::fs::remove_dir_all(&root);

    // Hosted MCP and hosted export share the common scrub: the
    // same corpus task loses its withheld documentation entry on
    // both surfaces while the visible and external entries stay.
    let mut corpus = acme_corpus();
    corpus.tasks[0].documentation = vec![
        "docs/DOC-1".to_string(),
        "docs/DOC-2".to_string(),
        "https://example.com/spec".to_string(),
    ];
    let registry = Arc::new(RegistryService::new(
        Arc::new(InMemoryRegistryStore::new()),
        Arc::new(InMemoryAuditSink::new()),
    ));
    let alice_ctx = context_for("alice").await;
    register(&registry, &alice_ctx, "src-main", "proj-main").await;
    let loader = Arc::new(InMemoryCorpusLoader::new());
    loader.insert(&source_hrn("acme", "src-main"), corpus.clone());
    let service = Arc::new(HostedQueryService::new(
        Arc::new(HostedAuthorizer::new(effective(
            "documentation-v3",
            POLICY_REV1,
        ))),
        registry,
        loader,
    ));
    let call = HostedToolCall {
        source_hrn: "hrn:hodei:boards:global:acme:BacklogSource/src-main".to_string(),
        name: "get_task".to_string(),
        arguments: serde_json::json!({"taskId": "HDB-1"}),
    };
    let result = call_hosted_tool(
        &TestAuthenticator,
        &Credentials::bearer("alice"),
        &service,
        call,
    )
    .await
    .expect("mcp get_task");
    assert_eq!(
        result["documentation"],
        serde_json::json!(["docs/DOC-1", "https://example.com/spec"]),
        "{result}"
    );
    assert!(!result.to_string().contains("DOC-2"), "{result}");

    let scope = service
        .scope_for_source(&alice_ctx, &source_hrn("acme", "src-main"))
        .expect("scope");
    let export = hosted_export(
        service.authorizer().as_ref(),
        &alice_ctx,
        &scope,
        &fixture_project(),
        &corpus,
    );
    let rendered = export.snapshot.to_string();
    assert!(!rendered.contains("DOC-2"), "{rendered}");
    assert!(rendered.contains("docs/DOC-1"), "{rendered}");
    assert!(rendered.contains("https://example.com/spec"), "{rendered}");
}
