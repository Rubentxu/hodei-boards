//! Explanation tests: eligibility and why reports through the
//! hosted query service and the MCP tools, naming authorized
//! blockers and hiding unauthorized ones.

use super::*;

#[tokio::test]
async fn hosted_eligibility_washes_hidden_dependencies_and_declares_provider() {
    let loader = Arc::new(InMemoryCorpusLoader::new());
    let mut corpus = HostedCorpus::default();
    corpus.config = config();
    corpus.tasks = vec![
        task("HDB-1", "Visible Work", "To Do", &["HDB-9"]),
        task("HDB-9", "Secret Dependency Title", "To Do", &[]),
    ];
    loader.insert(&source_hrn(), corpus);
    let registry = Arc::new(hodei_boards::registry::RegistryService::new(
        Arc::new(hodei_boards_store::registry::InMemoryRegistryStore::new()),
        Arc::new(hodei_boards::audit::InMemoryAuditSink::new()),
    ));
    let alice = context_for("alice").await;
    // Registry binding lets scope_for_source resolve the same source.
    register_source(&registry, &alice);
    let service = HostedQueryService::new(authorizer(), registry, loader);
    let scope = service
        .scope_for_source(&alice, &source_hrn())
        .expect("scope");

    // Uncomposed claim service: claim dimension unknown, fail-closed.
    let report = service
        .explain_task_eligibility(&alice, &scope, "HDB-1", 1_000, None)
        .await
        .expect("explains without claims service");
    assert_eq!(report.provider, PROVIDER_HOSTED_SQL);
    assert_eq!(report.claim_state, "unknown");
    assert!(!report.eligible, "uncomposed provider must not guess free");
    assert_eq!(report.hidden_or_missing_dependencies, 1);
    assert!(
        report.delegation_supported,
        "hosted provider offers verified delegation"
    );
    let rendered = format!("{:?}", report);
    assert!(
        !rendered.contains("HDB-9"),
        "hidden dependency id leaked: {rendered}"
    );
    assert!(
        !rendered.contains("Secret Dependency"),
        "hidden title leaked: {rendered}"
    );

    // Withheld task itself is NotFound, exactly like get_task.
    let error = service
        .explain_task_eligibility(&alice, &scope, "HDB-9", 1_000, None)
        .await
        .expect_err("withheld task must be invisible");
    assert!(matches!(error, HostedClaimError::NotFound), "{error:?}");
}

#[tokio::test]
async fn hosted_mcp_tools_share_the_claim_use_cases() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("store"));
    let claims = Arc::new(HostedClaimService::new(store, authorizer()));
    let loader = Arc::new(InMemoryCorpusLoader::new());
    let mut corpus = HostedCorpus::default();
    corpus.config = config();
    corpus.tasks = vec![task("HDB-1", "Visible Work", "To Do", &[])];
    loader.insert(&source_hrn(), corpus);
    let registry = Arc::new(hodei_boards::registry::RegistryService::new(
        Arc::new(hodei_boards_store::registry::InMemoryRegistryStore::new()),
        Arc::new(hodei_boards::audit::InMemoryAuditSink::new()),
    ));
    let alice = context_for("alice").await;
    register_source(&registry, &alice);
    let service = HostedQueryService::new(authorizer(), registry, loader).with_claims(claims);

    let credentials = Credentials::bearer("alice");
    let explained = call_hosted_tool(
        &TestAuthenticator,
        &credentials,
        &service,
        HostedToolCall {
            source_hrn: source_hrn().canonical(),
            name: "task_explain_eligibility".to_string(),
            arguments: json!({"taskId": "HDB-1"}),
        },
    )
    .await
    .expect("hosted MCP explains");
    assert_eq!(
        explained["provider"],
        json!(PROVIDER_HOSTED_SQL),
        "{explained}"
    );
    assert_eq!(explained["eligible"], json!(true), "{explained}");

    let claimed = call_hosted_tool(
        &TestAuthenticator,
        &credentials,
        &service,
        HostedToolCall {
            source_hrn: source_hrn().canonical(),
            name: "task_claim".to_string(),
            arguments: json!({"taskId": "HDB-1", "leaseTtlSeconds": 3600}),
        },
    )
    .await
    .expect("hosted MCP claims");
    assert_eq!(claimed["generation"], json!(1), "{claimed}");

    let bob_credentials = Credentials::bearer("bob");
    let contended = call_hosted_tool(
        &TestAuthenticator,
        &bob_credentials,
        &service,
        HostedToolCall {
            source_hrn: source_hrn().canonical(),
            name: "task_claim".to_string(),
            arguments: json!({"taskId": "HDB-1", "leaseTtlSeconds": 3600}),
        },
    )
    .await
    .expect_err("bob contends through hosted MCP");
    assert!(
        contended.to_string().contains("held by another actor"),
        "{contended}"
    );
}

/// Criterion 2 (hosted why): an authorized visible blocker is
/// named with its rank and tie-break keys, while a blocker outside
/// the caller's visible corpus is counted, never named.
#[tokio::test]
async fn hosted_why_names_authorized_blockers_and_hides_unauthorized_ones() {
    let service = HostedClaimService::new(
        Arc::new(SqliteOperationStore::in_memory().expect("store")),
        next_authorizer(),
    );
    let alice = context_for("alice").await;
    let tasks = vec![
        next_task("HDB-1", "low", &[]),
        next_task("HDB-2", "high", &["HDB-1"]),
    ];

    let mut reports = Vec::new();
    for candidate in &tasks {
        reports.push(
            service
                .explain_eligibility(&alice, &scope(), candidate, &tasks, &config(), 1_000, None)
                .await
                .expect("explain candidate"),
        );
    }
    let why = build_why_reports(build_next_candidates(&tasks, &reports, &config()));
    let blocked = why
        .iter()
        .find(|entry| entry.task_id == "HDB-2")
        .expect("HDB-2 why");
    assert!(!blocked.eligible);
    assert_eq!(blocked.rank, None);
    assert_eq!(blocked.selected_next_task_id.as_deref(), Some("HDB-1"));
    assert_eq!(blocked.eligibility.visible_blocking_dependencies, ["HDB-1"]);
    assert_eq!(blocked.tie_break_keys[0], "eligible=false");
    assert_eq!(blocked.tie_break_keys[1], "priority-rank=3");

    // Same task explained against a corpus that hides the blocker:
    // counted, never named anywhere in the rendering.
    let hidden_report = service
        .explain_eligibility(
            &alice,
            &scope(),
            &tasks[1],
            &tasks[1..],
            &config(),
            1_000,
            None,
        )
        .await
        .expect("explain with hidden blocker");
    assert_eq!(hidden_report.hidden_or_missing_dependencies, 1);
    let hidden_why = build_why_reports(build_next_candidates(
        &tasks[1..],
        &[hidden_report],
        &config(),
    ));
    let rendered = hodei_boards::task_claims::render_why_plain(&hidden_why[0]);
    assert!(
        !rendered.contains("HDB-1"),
        "hidden blocker must never be named: {rendered}"
    );
}
