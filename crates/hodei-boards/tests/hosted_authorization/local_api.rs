//! Gated local API tests: compat routes filtered per
//! identity by the hosted gate, per-record partial
//! mutations, and reference validation without an
//! existence oracle.

use super::*;

#[tokio::test]
async fn ac1_ac2_local_api_hosted_gate_filters_compat_routes() {
    use hodei_boards::hosted::{HostedGate, TrustedScope};
    use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
    use std::net::IpAddr;

    let root = copy_fixture("gate");
    let project = ProjectContext::open(&root).expect("fixture project copy");
    let scope =
        TrustedScope::new("acme", None, source_hrn("acme", "src-main")).expect("trusted scope");
    let authorizer = Arc::new(HostedAuthorizer::new(effective(
        "local-rev1",
        LOCAL_GATE_POLICY,
    )));
    let gate = Arc::new(HostedGate::new(
        Arc::new(TestAuthenticator),
        authorizer,
        scope,
    ));
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
        .with_hosted_gate(gate);
    let app = local_router(state);

    // No credentials: fail-closed before any handler.
    let (status, _) = local_call(app.clone(), "GET", None, "/api/tasks").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Alice sees only TASK-1; Beta and everything else stay hidden.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/tasks").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("TASK-1"), "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");

    // The route target denies every non-permitted id uniformly
    // (403), including absent ones, so existence is not revealed.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/tasks/TASK-2").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(!body.contains("Beta"), "{body}");

    // Middleware denies bob at the collection level only for write;
    // read of a specific withheld task is denied per-record (403 from
    // the route target) and never returns its content.
    let (status, body) = local_call(app.clone(), "GET", Some("bob"), "/api/tasks/TASK-1").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(!body.contains("Alpha"), "{body}");

    // Cross-account principal: uniform 404, no existence hint.
    let (status, body) = local_call(app.clone(), "GET", Some("carol"), "/api/tasks").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // Search runs over the filtered corpus: snippets only from visible.
    let (status, body) =
        local_call(app.clone(), "GET", Some("alice"), "/api/search?query=Beta").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("Beta"), "{body}");

    let (status, body) =
        local_call(app.clone(), "GET", Some("alice"), "/api/search?query=Alpha").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Alpha"), "{body}");

    // Statistics count only the visible subset.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/statistics").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stats: serde_json::Value = serde_json::from_str(&body).expect("stats json");
    assert_eq!(stats["totalTasks"], serde_json::json!(1), "{body}");

    // Documents and decisions filter per record as well.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/docs").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Architecture"), "{body}");
    assert!(!body.contains("Plain Note"), "{body}");

    let (status, _) = local_call(app.clone(), "GET", Some("alice"), "/api/docs/doc-5").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let _ = std::fs::remove_dir_all(&root);
}

// ---- HDB-27 reopening criteria (independent verifier bypasses) ----

#[tokio::test]
async fn local_api_cleanup_preview_filters_per_record_and_execute_is_partial() {
    let root = copy_fixture("cleanup-preview");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    replace_in_file(&beta, "status: In Progress", "status: Done");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "cleanup-v2");

    // Bob holds ReadSource only: the preview counts and shows nothing.
    let (status, body) =
        local_call(app.clone(), "GET", Some("bob"), "/api/tasks/cleanup?age=0").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let preview: serde_json::Value = serde_json::from_str(&body).expect("preview json");
    assert_eq!(preview["count"], serde_json::json!(0), "{body}");
    assert_eq!(preview["tasks"], serde_json::json!([]), "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");

    // Alice sees only her visible record: TASK-1 is not terminal in
    // this copy, so her count is also zero and TASK-2 stays hidden.
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/tasks/cleanup?age=0",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    let _ = std::fs::remove_dir_all(&root);

    // Execute is partial: the authorized terminal task archives,
    // the withheld one neither moves nor appears in the response.
    let root = copy_fixture("cleanup-execute");
    let alpha = root.join("backlog/tasks/task-1 - Alpha.md");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    replace_in_file(&alpha, "status: To Do", "status: Done");
    replace_in_file(&beta, "status: In Progress", "status: Done");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "cleanup-v2");
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/tasks/cleanup?age=0",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let preview: serde_json::Value = serde_json::from_str(&body).expect("preview json");
    assert_eq!(preview["count"], serde_json::json!(1), "{body}");
    assert_eq!(
        preview["tasks"][0]["id"],
        serde_json::json!("TASK-1"),
        "{body}"
    );

    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/cleanup/execute",
        Some(r#"{"taskIds":["TASK-1","TASK-2"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("execute json");
    assert_eq!(result["movedCount"], serde_json::json!(1), "{body}");
    assert_eq!(result["totalCount"], serde_json::json!(2), "{body}");
    assert_eq!(
        result["coverage"]["partial"],
        serde_json::json!(true),
        "{body}"
    );
    assert_eq!(
        result["coverage"]["withheld"]["tasks"],
        serde_json::json!(1),
        "{body}"
    );
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    assert!(!alpha.exists(), "authorized TASK-1 must archive");
    assert!(root
        .join("backlog/archive/tasks/task-1 - Alpha.md")
        .exists());
    assert!(beta.exists(), "withheld TASK-2 must not move");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn local_api_project_file_requires_owner_read_decision() {
    let root = copy_fixture("project-file");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "project-file-v2");

    // Visible task file: raw content served.
    let uri = "/api/project-file?path=backlog%2Ftasks%2Ftask-1%20-%20Alpha.md";
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Handles login"), "{body}");

    // Withheld task file: uniform not-found, no content, no path echo.
    let uri = "/api/project-file?path=backlog%2Ftasks%2Ftask-2%20-%20Beta.md";
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("Beta endpoint"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    assert!(!body.contains("task-2"), "{body}");

    // Bob holds ReadSource only: even the visible file is denied.
    let uri = "/api/project-file?path=backlog%2Ftasks%2Ftask-1%20-%20Alpha.md";
    let (status, body) = local_call(app.clone(), "GET", Some("bob"), uri).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("Handles login"), "{body}");

    // Visible document serves; the unpermitted plain file does not.
    let uri = "/api/project-file?path=backlog%2Fdocs%2Fdoc-1%20-%20Architecture.md";
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("shared Fuse"), "{body}");
    let uri = "/api/project-file?path=backlog%2Fdocs%2FPlain%20Note.md";
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("Plain"), "{body}");

    // Visible decision serves.
    let uri = "/api/project-file?path=backlog%2Fdecisions%2Fdecision-1%20-%20Adopt%20Fuse.md";
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Adopt"), "{body}");

    // Traversal and absolute escapes stay confined and uniform.
    for uri in [
        "/api/project-file?path=%2E%2E%2Foutside.txt",
        "/api/project-file?path=%2Fetc%2Fpasswd",
        "/api/project-file?path=backlog%2Ftasks%2F..%2F..%2F..%2Foutside.txt",
    ] {
        let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri} -> {body}");
        assert!(!body.contains("root:"), "{body}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn local_api_batch_move_reorder_partial_with_anonymous_coverage() {
    let root = copy_fixture("batch-move");
    let alpha = root.join("backlog/tasks/task-1 - Alpha.md");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "batch-v2");

    // Move with only a withheld record: nothing mutates or returns.
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/move",
        Some(r#"{"taskIds":["TASK-2"],"targetStatus":"Done"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("move json");
    assert_eq!(result["success"], serde_json::json!(false), "{body}");
    assert_eq!(result["tasks"], serde_json::json!([]), "{body}");
    assert_eq!(result["failures"], serde_json::json!([]), "{body}");
    assert_eq!(
        result["coverage"]["withheld"]["tasks"],
        serde_json::json!(1),
        "{body}"
    );
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    assert!(
        std::fs::read_to_string(&beta)
            .expect("beta file")
            .contains("status: In Progress"),
        "withheld TASK-2 must not move"
    );

    // Move mixed: the authorized record moves, the withheld stays.
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/move",
        Some(r#"{"taskIds":["TASK-1","TASK-2"],"targetStatus":"Done"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("move json");
    assert_eq!(
        result["tasks"].as_array().expect("tasks").len(),
        1,
        "{body}"
    );
    assert_eq!(
        result["tasks"][0]["id"],
        serde_json::json!("TASK-1"),
        "{body}"
    );
    assert_eq!(
        result["coverage"]["partial"],
        serde_json::json!(true),
        "{body}"
    );
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    assert!(std::fs::read_to_string(&alpha)
        .expect("alpha file")
        .contains("status: Done"));
    assert!(std::fs::read_to_string(&beta)
        .expect("beta file")
        .contains("status: In Progress"));
    let _ = std::fs::remove_dir_all(&root);

    // Reorder with a withheld primary moves nothing; with a visible
    // primary and withheld neighbors only the primary is touched.
    let root = copy_fixture("batch-reorder");
    let alpha = root.join("backlog/tasks/task-1 - Alpha.md");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    let gamma = root.join("backlog/tasks/task-10 - Gamma.md");
    let gamma_before = std::fs::read_to_string(&gamma).expect("gamma file");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "batch-v2");
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/reorder",
        Some(r#"{"taskId":"TASK-2","targetStatus":"To Do","orderedTaskIds":["TASK-2","TASK-1"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("reorder json");
    assert_eq!(result["success"], serde_json::json!(false), "{body}");
    assert_eq!(result["changedTasks"], serde_json::json!([]), "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    assert!(std::fs::read_to_string(&beta)
        .expect("beta file")
        .contains("status: In Progress"));

    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/reorder",
        Some(
            r#"{"taskId":"TASK-1","targetStatus":"In Progress","orderedTaskIds":["TASK-10","TASK-1","TASK-2"]}"#,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("reorder json");
    assert_eq!(result["task"]["id"], serde_json::json!("TASK-1"), "{body}");
    assert_eq!(
        result["coverage"]["withheld"]["tasks"],
        serde_json::json!(2),
        "{body}"
    );
    assert!(!body.contains("TASK-10"), "{body}");
    assert!(!body.contains("Gamma"), "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(std::fs::read_to_string(&alpha)
        .expect("alpha file")
        .contains("status: In Progress"));
    assert_eq!(
        std::fs::read_to_string(&gamma).expect("gamma file"),
        gamma_before,
        "withheld neighbor must not be rewritten"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn local_api_duplicates_preview_and_repair_are_per_record_partial() {
    let root = copy_fixture("duplicates");
    let tasks_dir = root.join("backlog/tasks");
    let record = |id: &str, title: &str| {
        format!(
            "---\nid: {id}\ntitle: {title}\nstatus: To Do\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\n---\n\n## Description\n\n{title} body.\n"
        )
    };
    let visible_copy = tasks_dir.join("task-01 - Alpha Copy.md");
    std::fs::write(&visible_copy, record("TASK-1", "Alpha Copy")).expect("visible copy");
    let hidden_one = tasks_dir.join("task-9 - Hidden One.md");
    let hidden_two = tasks_dir.join("task-09 - Hidden Two.md");
    std::fs::write(&hidden_one, record("TASK-9", "Hidden Secret One")).expect("hidden one");
    std::fs::write(&hidden_two, record("TASK-9", "Hidden Secret Two")).expect("hidden two");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "duplicates-v2");

    // Bob (ReadSource only) previews an empty diagnosis.
    let (status, body) = local_call(app.clone(), "GET", Some("bob"), "/api/tasks/duplicates").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let bob_plan: serde_json::Value = serde_json::from_str(&body).expect("bob plan");
    assert_eq!(bob_plan["groups"], serde_json::json!([]), "{body}");
    assert_eq!(bob_plan["changes"], serde_json::json!([]), "{body}");
    assert!(!body.contains("TASK-1"), "{body}");
    assert!(!body.contains("Alpha"), "{body}");

    // Alice previews only the TASK-1 group; the TASK-9 group and its
    // changes never appear.
    let (status, body) =
        local_call(app.clone(), "GET", Some("alice"), "/api/tasks/duplicates").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let plan: serde_json::Value = serde_json::from_str(&body).expect("alice plan");
    assert_eq!(
        plan["groups"].as_array().expect("groups").len(),
        1,
        "{body}"
    );
    assert_eq!(
        plan["groups"][0]["id"],
        serde_json::json!("TASK-1"),
        "{body}"
    );
    assert_eq!(
        plan["changes"].as_array().expect("changes").len(),
        1,
        "{body}"
    );
    assert!(!body.contains("TASK-9"), "{body}");
    assert!(!body.contains("Hidden Secret"), "{body}");
    let fingerprint = plan["fingerprint"]
        .as_str()
        .expect("fingerprint")
        .to_string();
    let target_path = plan["changes"][0]["targetPath"]
        .as_str()
        .expect("target path")
        .to_string();
    let source_path = plan["changes"][0]["sourcePath"]
        .as_str()
        .expect("source path")
        .to_string();

    // Repair applies only the authorized rename.
    let payload = format!(r#"{{"fingerprint":"{fingerprint}"}}"#);
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/duplicates",
        Some(&payload),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("repair json");
    assert_eq!(result["repairedFiles"], serde_json::json!(1), "{body}");
    assert_eq!(
        result["coverage"]["withheld"]["tasks"],
        serde_json::json!(1),
        "{body}"
    );
    assert!(!body.contains("TASK-9"), "{body}");
    assert!(!body.contains("Hidden Secret"), "{body}");
    let _ = &visible_copy;
    assert!(
        !root.join(&source_path).exists(),
        "authorized source must be renamed: {source_path}"
    );
    assert!(root.join(&target_path).exists(), "renamed copy must land");
    assert!(hidden_one.exists(), "withheld duplicate must stay");
    assert!(hidden_two.exists(), "withheld duplicate must stay");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn local_api_detail_list_search_overview_scrub_hidden_references_and_readiness() {
    use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
    use std::net::IpAddr;

    let root = copy_fixture("scrub-references");
    let alpha = root.join("backlog/tasks/task-1 - Alpha.md");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    replace_in_file(&alpha, "dependencies: []", "dependencies:\n  - TASK-2");
    replace_in_file(&beta, "status: In Progress", "status: Done");
    let project = ProjectContext::open(&root).expect("project copy");
    let scope =
        hodei_boards::hosted::TrustedScope::new("acme", None, source_hrn("acme", "src-main"))
            .expect("trusted scope");
    let gate = Arc::new(hodei_boards::hosted::HostedGate::new(
        Arc::new(TestAuthenticator),
        Arc::new(HostedAuthorizer::new(effective(
            "scrub-v2",
            LOCAL_GATE_POLICY_V2,
        ))),
        scope,
    ));
    let mut state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
        .with_hosted_gate(gate);
    state.mark_workspace_project("alpha".to_string(), root.join("backlog-workspace.yml"));
    let app = local_router(state);

    // Detail: dependencies washed, readiness blocked but anonymous,
    // graph without the missing node or its edges.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/tasks/TASK-1").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let detail: serde_json::Value = serde_json::from_str(&body).expect("detail json");
    assert_eq!(detail["dependencies"], serde_json::json!([]), "{body}");
    assert_eq!(
        detail["readiness"]["isBlocked"],
        serde_json::json!(true),
        "{body}"
    );
    assert_eq!(
        detail["readiness"]["isReady"],
        serde_json::json!(false),
        "{body}"
    );
    assert_eq!(
        detail["readiness"]["missingDependencies"],
        serde_json::json!([]),
        "{body}"
    );
    assert_eq!(
        detail["readiness"]["blockingDependencies"],
        serde_json::json!([]),
        "{body}"
    );
    let node_ids: Vec<&str> = detail["dependencyGraph"]["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .filter_map(|node| node["id"].as_str())
        .collect();
    assert!(!node_ids.contains(&"TASK-2"), "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");

    // List and search serialize the same washed dependencies.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/tasks").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    let list: serde_json::Value = serde_json::from_str(&body).expect("list json");
    let listed = list
        .as_array()
        .expect("list")
        .iter()
        .find(|task| task["id"] == "TASK-1")
        .expect("TASK-1 listed");
    assert_eq!(listed["dependencies"], serde_json::json!([]), "{body}");

    let (status, body) =
        local_call(app.clone(), "GET", Some("alice"), "/api/search?query=Alpha").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");

    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/statistics").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");

    // Workspace overview with records scrubs the same way.
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/overview?records=true",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    let overview: serde_json::Value = serde_json::from_str(&body).expect("overview json");
    let overview_task = overview["tasks"]
        .as_array()
        .expect("overview tasks")
        .iter()
        .find(|task| task["id"] == "TASK-1")
        .expect("TASK-1 in overview");
    assert_eq!(
        overview_task["dependencies"],
        serde_json::json!([]),
        "{body}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn workspace_router_gated_composition_filters_own_routes() {
    use hodei_boards::interfaces::local_api::{workspace_router, LocalApiState, WorkspaceApiState};
    use hodei_boards_backlog::config::BacklogConfig;
    use hodei_boards_backlog::project::{
        ConfigLocation, ProjectContext as WorkspaceProjectContext,
    };
    use hodei_boards_backlog::workspace::WorkspaceProject;
    use std::collections::HashMap;
    use std::net::IpAddr;

    let alpha_root = copy_fixture("workspace-alpha");
    let alpha_file = alpha_root.join("backlog/tasks/task-1 - Alpha.md");
    replace_in_file(&alpha_file, "dependencies: []", "dependencies:\n  - TASK-2");

    let ws_root = copy_fixture("workspace-root");
    let records = ws_root.join("records");
    std::fs::create_dir_all(records.join("docs")).expect("records docs");
    std::fs::create_dir_all(records.join("decisions")).expect("records decisions");
    let fixture_docs = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../compat/fixtures/hdb16-populated/backlog");
    for name in ["doc-1 - Architecture.md", "Plain Note.md"] {
        std::fs::copy(
            fixture_docs.join("docs").join(name),
            records.join("docs").join(name),
        )
        .expect("copy record doc");
    }
    for name in [
        "decision-1 - Adopt Fuse.md",
        "decision-2 - Pending Choice.md",
    ] {
        std::fs::copy(
            fixture_docs.join("decisions").join(name),
            records.join("decisions").join(name),
        )
        .expect("copy record decision");
    }
    let manifest = ws_root.join("backlog-workspace.yml");
    std::fs::write(&manifest, "projects:\n  alpha: {path: alpha}\n").expect("manifest");

    let scope =
        hodei_boards::hosted::TrustedScope::new("acme", None, source_hrn("acme", "src-main"))
            .expect("trusted scope");
    let gate = Arc::new(hodei_boards::hosted::HostedGate::new(
        Arc::new(TestAuthenticator),
        Arc::new(HostedAuthorizer::new(effective(
            "workspace-v2",
            LOCAL_GATE_POLICY_V2,
        ))),
        scope,
    ));
    let alpha_project = ProjectContext::open(&alpha_root).expect("alpha project");
    let mut alpha_state =
        LocalApiState::new(alpha_project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
            .with_hosted_gate(Arc::clone(&gate));
    alpha_state.mark_workspace_project("alpha".to_string(), manifest.clone());
    let records_context = WorkspaceProjectContext {
        root: ws_root.clone(),
        backlog_dir_name: "records".to_string(),
        backlog_path: records.clone(),
        config_path: manifest.clone(),
        config_source: ConfigLocation::Folder,
        config: BacklogConfig::default(),
        config_written: false,
        checkout: None,
    };
    // The records state is composed WITHOUT a gate on purpose: the
    // workspace composition must close over the alpha gate instead
    // of serving its own routes open (criterion 6).
    let records_state =
        LocalApiState::new(records_context, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let mut states: HashMap<String, LocalApiState> = HashMap::new();
    states.insert("alpha".to_string(), alpha_state);
    let ws_state = WorkspaceApiState::new(
        manifest,
        "records".to_string(),
        vec![WorkspaceProject {
            id: "alpha".to_string(),
            path: alpha_root.clone(),
            name: None,
            error: None,
        }],
        states,
        records_state,
        "127.0.0.1",
        IpAddr::from([127, 0, 0, 1]),
    );
    let app = workspace_router(ws_state);

    // Own routes refuse anonymous callers.
    let (status, body) = local_call(app.clone(), "GET", None, "/workspace/api/record-index").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert!(!body.contains("Architecture"), "{body}");
    let (status, _) = local_call(app.clone(), "GET", None, "/workspace/api/docs").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = local_call(app.clone(), "GET", None, "/api/workspace").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Alice sees only permitted records, raw content included.
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/workspace/api/record-index",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Architecture"), "{body}");
    assert!(body.contains("shared Fuse"), "{body}");
    assert!(!body.contains("Plain Note"), "{body}");
    assert!(body.contains("Adopt Fuse"), "{body}");
    assert!(!body.contains("Pending Choice"), "{body}");

    // Bob (ReadSource only) gets an empty index.
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("bob"),
        "/workspace/api/record-index",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let index: serde_json::Value = serde_json::from_str(&body).expect("index json");
    assert_eq!(index["docs"], serde_json::json!([]), "{body}");
    assert_eq!(index["decisions"], serde_json::json!([]), "{body}");

    // Records docs route filters per record as well.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/workspace/api/docs").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Architecture"), "{body}");
    assert!(!body.contains("Plain Note"), "{body}");

    // Listing requires the source decision, then names projects.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/workspace").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("alpha"), "{body}");

    // Nested project routes stay gated and scrubbed.
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/alpha/api/tasks",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/projects/alpha/api/overview?records=true",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    let _ = std::fs::remove_dir_all(&alpha_root);
    let _ = std::fs::remove_dir_all(&ws_root);
}

// ---- HDB-27 second adversarial hunt (N1-N5) ----

const LOCAL_GATE_POLICY_NOTES_WRITE: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/Notes.md");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteDocument", resource == Boards::Document::"hrn:hodei:boards:global:acme:Document/Notes.md");
"#;

#[tokio::test]
async fn local_api_document_files_put_and_open_require_write_decision() {
    let root = copy_fixture("docfiles-write");
    let plain = root.join("backlog/docs/Plain Note.md");
    let before = std::fs::read_to_string(&plain).expect("plain before");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "docfiles-v3");

    // WriteSource alone (alice and bob) must not overwrite an
    // ordinary document they hold no document permission for.
    for who in ["alice", "bob"] {
        let (status, body) = local_call_body(
            app.clone(),
            "PUT",
            Some(who),
            "/api/document-files?path=Plain%20Note.md",
            Some(r#"{"content":"PWNED_BY_WRITE_SOURCE"}"#),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{who}: {body}");
        assert_eq!(body, r#"{"error":"Document not found"}"#, "{who}");
        assert_eq!(
            std::fs::read_to_string(&plain).expect("plain after"),
            before,
            "{who} must not overwrite the withheld document"
        );
    }

    // Open-in-editor shares the uniform answer: withheld and
    // missing paths are indistinguishable (no existence oracle).
    let (status, withheld_body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/document-files/open-in-editor?path=Plain%20Note.md",
        None,
    )
    .await;
    let (missing_status, missing_body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/document-files/open-in-editor?path=Nope%20Missing.md",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{withheld_body}");
    assert_eq!(missing_status, StatusCode::NOT_FOUND, "{missing_body}");
    assert_eq!(
        withheld_body, missing_body,
        "open-in-editor must not be an oracle"
    );

    // Authorized control: a WriteDocument grant on the file lets
    // the same routes work, and the disk change lands.
    let notes = root.join("backlog/docs/Notes.md");
    std::fs::write(&notes, "# Notes\n\noriginal notes body\n").expect("notes fixture");
    let policy = format!("{LOCAL_GATE_POLICY_V2}{LOCAL_GATE_POLICY_NOTES_WRITE}");
    let app = gated_local_app(&root, &policy, "docfiles-notes-v3");
    let (status, body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/document-files?path=Notes.md",
        Some(r#"{"content":"authorized notes update"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(std::fs::read_to_string(&notes)
        .expect("notes after")
        .contains("authorized notes update"));
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/document-files/open-in-editor?path=Notes.md",
        None,
    )
    .await;
    assert_ne!(status, StatusCode::NOT_FOUND, "{body}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn local_api_canonical_paths_decide_on_real_owner() {
    let root = copy_fixture("canonical-paths");
    let beta_target = "backlog/tasks/task-2 - Beta.md";
    std::os::unix::fs::symlink(beta_target, root.join("alias-beta.md")).expect("alias beta");
    std::os::unix::fs::symlink(
        "backlog/tasks/task-1 - Alpha.md",
        root.join("alias-alpha.md"),
    )
    .expect("alias alpha");
    std::os::unix::fs::symlink("tasks", root.join("backlog/linkdir")).expect("linkdir");
    std::os::unix::fs::symlink(
        "../tasks/task-2 - Beta.md",
        root.join("backlog/assets/evil.md"),
    )
    .expect("asset evil");
    std::os::unix::fs::symlink("logo.txt", root.join("backlog/assets/good.txt"))
        .expect("asset good");
    std::os::unix::fs::symlink(
        "../tasks/task-2 - Beta.md",
        root.join("backlog/docs/EvilNote.md"),
    )
    .expect("doc evil alias");
    let outside_name = format!(
        "{}-outside.txt",
        root.file_name().expect("root name").to_string_lossy()
    );
    let outside = root.parent().expect("temp parent").join(&outside_name);
    std::fs::write(&outside, "SECRET_OUTSIDE_CHECKOUT").expect("outside fixture");
    std::os::unix::fs::symlink(&outside, root.join("escape.txt")).expect("escape alias");

    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "canonical-v3");

    // Symlink alias and symlinked directory onto the withheld task:
    // canonical owner TASK-2 is not readable, so uniform 404.
    for uri in [
        "/api/project-file?path=alias-beta.md",
        "/api/project-file?path=backlog%2Flinkdir%2Ftask-2%20-%20Beta.md",
    ] {
        let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri} -> {body}");
        assert!(!body.contains("Beta endpoint"), "{uri} -> {body}");
        assert!(!body.contains("task-2"), "{uri} -> {body}");
    }

    // The same aliases onto the visible task keep working: the
    // canonical owner is readable.
    for uri in [
        "/api/project-file?path=alias-alpha.md",
        "/api/project-file?path=backlog%2Flinkdir%2Ftask-1%20-%20Alpha.md",
    ] {
        let (status, body) = local_call(app.clone(), "GET", Some("alice"), uri).await;
        assert_eq!(status, StatusCode::OK, "{uri} -> {body}");
        assert!(body.contains("Handles login"), "{uri} -> {body}");
    }

    // A symlink escaping the checkout entirely is refused the same way.
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/project-file?path=escape.txt",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("SECRET_OUTSIDE"), "{body}");

    // Open-in-editor through the alias decides on the canonical
    // owner too: bob (WriteSource only) gets the uniform 404, not
    // an editor launch on the withheld file.
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("bob"),
        "/api/project-file/open-in-editor",
        Some(r#"{"path":"alias-beta.md"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("Beta"), "{body}");

    // Assets: an alias escaping the assets folder is 404 even
    // though ReadSource passes; an alias staying inside works.
    let (status, body) = local_call(app.clone(), "GET", Some("bob"), "/assets/evil.md").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("Beta endpoint"), "{body}");
    let (status, body) = local_call(app.clone(), "GET", Some("bob"), "/assets/good.txt").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("asset-body"), "{body}");
    let (status, body) = local_call(app.clone(), "GET", Some("bob"), "/assets/logo.txt").await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Document-files through an alias onto a withheld task file:
    // canonical escape from the docs folder, uniform 404.
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/document-files?path=EvilNote.md",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("Beta"), "{body}");

    // Authorized document alias: canonical owner Notes.md carries
    // the grant, so reads through the alias work.
    let notes = root.join("backlog/docs/Notes.md");
    std::fs::write(&notes, "# Notes\n\nvisible notes body\n").expect("notes fixture");
    std::os::unix::fs::symlink("Notes.md", root.join("backlog/docs/AliasNotes.md"))
        .expect("notes alias");
    let policy = format!("{LOCAL_GATE_POLICY_V2}{LOCAL_GATE_POLICY_NOTES_WRITE}");
    let app = gated_local_app(&root, &policy, "canonical-notes-v3");
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/document-files?path=AliasNotes.md",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("visible notes body"), "{body}");

    // Alias onto a managed document: the canonical owner (doc-1)
    // carries Alice's read grant, so the read works through the
    // alias; without a write grant the PUT stays uniformly denied.
    let arch = root.join("backlog/docs/doc-1 - Architecture.md");
    let arch_before = std::fs::read_to_string(&arch).expect("arch before");
    std::os::unix::fs::symlink(
        "doc-1 - Architecture.md",
        root.join("backlog/docs/AliasArch.md"),
    )
    .expect("arch alias");
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/document-files?path=AliasArch.md",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("shared Fuse"), "{body}");
    let (status, body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/document-files?path=AliasArch.md",
        Some(r#"{"content":"PWNED_VIA_MANAGED_ALIAS"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body, r#"{"error":"Document not found"}"#, "{body}");
    assert_eq!(
        std::fs::read_to_string(&arch).expect("arch after"),
        arch_before
    );

    let _ = std::fs::remove_file(&outside);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn local_api_milestone_mutations_skip_withheld_tasks() {
    // Rename: only write-authorized tasks are touched or named.
    let root = copy_fixture("milestone-rename");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    replace_in_file(&beta, "ordinal: 2000", "ordinal: 2000\nmilestone: m-0");
    let beta_before = std::fs::read_to_string(&beta).expect("beta before");
    let delta = root.join("backlog/tasks/task-12 - Delta.md");
    let delta_before = std::fs::read_to_string(&delta).expect("delta before");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "milestone-v3");
    let (status, body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/milestones/m-0",
        Some(r#"{"title":"Release Two","updateTasks":true}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("TASK-12"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    assert!(!body.contains("Delta"), "{body}");
    let renamed: serde_json::Value = serde_json::from_str(&body).expect("rename json");
    assert_eq!(
        renamed["coverage"]["partial"],
        serde_json::json!(true),
        "{body}"
    );
    assert_eq!(
        renamed["coverage"]["withheld"]["tasks"],
        serde_json::json!(2),
        "{body}"
    );
    assert_eq!(
        std::fs::read_to_string(&beta).expect("beta after"),
        beta_before,
        "withheld Beta must stay byte-identical"
    );
    assert_eq!(
        std::fs::read_to_string(&delta).expect("delta after"),
        delta_before,
        "withheld Delta must stay byte-identical"
    );
    let _ = std::fs::remove_dir_all(&root);

    // Delete with clear: same rule on a fresh copy.
    let root = copy_fixture("milestone-delete");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    replace_in_file(&beta, "ordinal: 2000", "ordinal: 2000\nmilestone: m-0");
    let beta_before = std::fs::read_to_string(&beta).expect("beta before");
    let alpha = root.join("backlog/tasks/task-1 - Alpha.md");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "milestone-del-v3");
    let (status, body) = local_call_body(
        app.clone(),
        "DELETE",
        Some("alice"),
        "/api/milestones/m-0",
        Some(r#"{"taskHandling":"clear"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert!(!body.contains("TASK-12"), "{body}");
    assert!(!body.contains("Beta"), "{body}");
    let removed: serde_json::Value = serde_json::from_str(&body).expect("remove json");
    assert_eq!(
        removed["coverage"]["withheld"]["tasks"],
        serde_json::json!(2),
        "{body}"
    );
    assert!(
        !std::fs::read_to_string(&alpha)
            .expect("alpha after")
            .contains("milestone: m-0"),
        "authorized Alpha must be cleared"
    );
    assert_eq!(
        std::fs::read_to_string(&beta).expect("beta after"),
        beta_before,
        "withheld Beta must stay byte-identical and keep its milestone"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn local_api_demote_cleans_only_authorized_references() {
    let root = copy_fixture("demote-cleanup");
    let beta = root.join("backlog/tasks/task-2 - Beta.md");
    let beta_before = std::fs::read_to_string(&beta).expect("beta before");
    assert!(
        beta_before.contains("TASK-1"),
        "fixture Beta references TASK-1"
    );
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "demote-v3");
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/TASK-1/demote",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let demoted: serde_json::Value = serde_json::from_str(&body).expect("demote json");
    assert_eq!(demoted["cleanedTaskIds"], serde_json::json!([]), "{body}");
    assert!(!body.contains("TASK-2"), "{body}");
    assert_eq!(
        demoted["coverage"]["partial"],
        serde_json::json!(true),
        "{body}"
    );
    assert_eq!(
        std::fs::read_to_string(&beta).expect("beta after"),
        beta_before,
        "withheld dependent must stay byte-identical"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn local_api_duplicates_references_text_scrubs_withheld_ids() {
    let root = copy_fixture("duplicates-text");
    let tasks_dir = root.join("backlog/tasks");
    let alpha_src = std::fs::read_to_string(tasks_dir.join("task-1 - Alpha.md")).expect("alpha");
    let alpha_named = alpha_src.replace("dependencies: []", "dependencies:\n  - TASK-2");
    std::fs::write(tasks_dir.join("task-1 - Alpha.md"), &alpha_named).expect("alpha named");
    std::fs::copy(
        tasks_dir.join("task-1 - Alpha.md"),
        tasks_dir.join("task-1 - AlphaCopy.md"),
    )
    .expect("alpha copy");
    std::fs::copy(
        tasks_dir.join("task-2 - Beta.md"),
        tasks_dir.join("task-2 - BetaCopy.md"),
    )
    .expect("beta copy");
    let beta_before = std::fs::read_to_string(tasks_dir.join("task-2 - Beta.md")).expect("beta");
    let beta_copy_before =
        std::fs::read_to_string(tasks_dir.join("task-2 - BetaCopy.md")).expect("beta copy");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "dup-text-v3");

    // Preview: ids are filtered and the line text no longer names
    // the withheld record either.
    let (status, body) =
        local_call(app.clone(), "GET", Some("alice"), "/api/tasks/duplicates").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !body.contains("TASK-2"),
        "preview leaks withheld id: {body}"
    );
    assert!(!body.contains("- TASK-2"), "preview text leaks: {body}");
    let plan: serde_json::Value = serde_json::from_str(&body).expect("plan json");
    let fingerprint = plan["fingerprint"]
        .as_str()
        .expect("fingerprint")
        .to_string();

    // Repair: same washing, withheld pair untouched on disk.
    let payload = format!(r#"{{"fingerprint":"{fingerprint}"}}"#);
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks/duplicates",
        Some(&payload),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("TASK-2"), "repair leaks withheld id: {body}");
    let result: serde_json::Value = serde_json::from_str(&body).expect("repair json");
    for reference in result["references"].as_array().expect("references") {
        assert!(
            !reference["text"].as_str().expect("text").contains("TASK-2"),
            "repair reference text leaks: {reference}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(tasks_dir.join("task-2 - Beta.md")).expect("beta after"),
        beta_before
    );
    assert_eq!(
        std::fs::read_to_string(tasks_dir.join("task-2 - BetaCopy.md")).expect("beta copy after"),
        beta_copy_before
    );
    let _ = std::fs::remove_dir_all(&root);
}

// ---- HDB-27 fix3: existence/relation oracle in reference validation ----
//
// With the gate active, a reference to a withheld task must be
// indistinguishable from a reference to a missing one in create_task
// and put_task validation: same status, same generic error text
// (naming only the caller-supplied id), no cycle path through
// withheld nodes. Visible references validate exactly as before.
// Chosen form: validation runs over the caller-visible corpus only,
// so retained = nonexistent for parent/dependency/self/cycle
// checks; a cycle whose path needs withheld nodes is not detected
// (observable identical to the no-cycle case) and no withheld edge
// is ever revealed. Without a gate the local messages are intact
// (covered by the api_local suite).

#[tokio::test]
async fn ac1_ac5_gated_reference_validation_has_no_existence_oracle() {
    let root = copy_fixture("oracle");
    let tasks_dir = root.join("backlog/tasks");
    let task1 = tasks_dir.join("task-1 - Alpha.md");
    let task2 = tasks_dir.join("task-2 - Beta.md");
    let task10 = tasks_dir.join("task-10 - Gamma.md");
    // Fixture graph: TASK-2 -> TASK-1 and TASK-10 -> TASK-1 on disk;
    // TASK-1 has no dependencies. Under LOCAL_GATE_POLICY_V2 alice
    // reads/writes only TASK-1, so TASK-2/TASK-12 are withheld.
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "oracle-rev1");

    // Missing dependency baseline (put_task).
    let (status, missing_body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":["TASK-999"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing_body}");
    assert!(
        missing_body.contains("do not exist: TASK-999"),
        "{missing_body}"
    );

    // Withheld dependency that would close a cycle: identical to
    // the missing case modulo the caller-supplied id; no edge or
    // cycle path is revealed.
    let (status, body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":["TASK-2"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body.replace("TASK-2", "TASK-999"), missing_body, "{body}");
    assert!(!body.contains("cycle") && !body.contains("->"), "{body}");

    // Withheld dependency without any cycle: same missing shape
    // (pre-fix this returned 200 and enumerated existing ids).
    let (status, body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":["TASK-12"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body.replace("TASK-12", "TASK-999"), missing_body, "{body}");
    assert!(!std::fs::read_to_string(&task1)
        .expect("alpha")
        .contains("- TASK-2"));

    // create_task analogues: missing, cyclic-withheld, acyclic-withheld.
    for (title, dep) in [
        ("OracleCreateMissing", "TASK-999"),
        ("OracleCreateCycle", "TASK-2"),
        ("OracleCreateHidden", "TASK-12"),
    ] {
        let payload = format!(r#"{{"title":"{title}","dependencies":["{dep}"]}}"#);
        let (status, body) = local_call_body(
            app.clone(),
            "POST",
            Some("alice"),
            "/api/tasks",
            Some(&payload),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{title}: {body}");
        assert_eq!(
            body.replace(dep, "TASK-999"),
            missing_body,
            "{title}: {body}"
        );
        assert!(!body.contains("cycle") && !body.contains("->"), "{body}");
    }

    // Parent references: missing baseline and withheld parents are
    // indistinguishable (retained parent was accepted pre-fix).
    let (status, parent_missing) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks",
        Some(r#"{"title":"ChildMissing","parentTaskId":"TASK-999"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{parent_missing}");
    assert!(
        parent_missing.contains("Parent task TASK-999 not found"),
        "{parent_missing}"
    );
    for withheld in ["TASK-2", "TASK-12"] {
        let payload = format!(r#"{{"title":"ChildWithheld","parentTaskId":"{withheld}"}}"#);
        let (status, body) = local_call_body(
            app.clone(),
            "POST",
            Some("alice"),
            "/api/tasks",
            Some(&payload),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{withheld}: {body}");
        assert_eq!(body.replace(withheld, "TASK-999"), parent_missing, "{body}");
    }

    // Non-cycle withheld dependency stays rejected after the
    // TASK-2 -> TASK-1 edge is removed from disk.
    replace_in_file(&task2, "dependencies:\n  - TASK-1", "dependencies: []");
    let (status, body) = local_call_body(
        app.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":["TASK-2"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body.replace("TASK-2", "TASK-999"), missing_body, "{body}");

    // Legitimate visible parent still creates (201).
    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/tasks",
        Some(r#"{"title":"ChildVisible","parentTaskId":"TASK-1"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // Visible dependency (TASK-10 readable under V3):
    // a cycle over visible nodes only keeps the exact local path
    // message; a cycle routed through the withheld TASK-2 is
    // invisible to validation and reveals nothing.
    let app3 = gated_local_app(&root, LOCAL_GATE_POLICY_V3, "oracle-rev3");
    let (status, body) = local_call_body(
        app3.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":["TASK-10"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.contains("These dependencies would create a cycle: TASK-1 -> TASK-10 -> TASK-1"),
        "{body}"
    );

    // TASK-10 -> TASK-2 (withheld) -> TASK-1: transitive hidden cycle.
    replace_in_file(
        &task10,
        "dependencies:\n  - TASK-1",
        "dependencies:\n  - TASK-2",
    );
    let (status, body) = local_call_body(
        app3.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":["TASK-10"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !body.contains("TASK-2") && !body.contains("cycle"),
        "{body}"
    );
    assert!(
        std::fs::read_to_string(&task1)
            .expect("alpha after visible dep")
            .contains("- TASK-10"),
        "visible dependency must persist"
    );

    // Clearing dependencies and creating with a visible dependency
    // both work exactly as before the gate existed.
    let (status, body) = local_call_body(
        app3.clone(),
        "PUT",
        Some("alice"),
        "/api/tasks/TASK-1",
        Some(r#"{"dependencies":[]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = local_call_body(
        app3.clone(),
        "POST",
        Some("alice"),
        "/api/tasks",
        Some(r#"{"title":"LegitCreate","dependencies":["TASK-10"]}"#),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(body.contains("TASK-10"), "{body}");

    // Documentation audit: neither create nor put validates document
    // existence, so missing and withheld references are accepted
    // identically and scrubbed from responses; no oracle exists.
    for (title, doc) in [
        ("DocMissing", "docs/doc-999"),
        ("DocWithheld", "docs/doc-2"),
    ] {
        let payload = format!(r#"{{"title":"{title}","documentation":["{doc}"]}}"#);
        let (status, body) = local_call_body(
            app3.clone(),
            "POST",
            Some("alice"),
            "/api/tasks",
            Some(&payload),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{title}: {body}");
        assert!(
            !body.contains("doc-2") && !body.contains("doc-999"),
            "{body}"
        );
    }

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn sync_gets_denied_uniformly_when_hosted_gated() {
    // HDB-316 dictamen: the sync reads (lanes, worktree inspect) must
    // deny in gated hosted mode exactly like the writes already did,
    // with the uniform 404 and no route/HEAD/reservation leak.
    let root = copy_fixture("sync-gated");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY_V2, "sync-gated-v2");

    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/sync/lanes").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        !body.contains("projectPath") && !body.contains("\"head\""),
        "{body}"
    );

    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/sync/worktree/inspect?taskId=TASK-1&sessionId=studio-x",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("worktree"), "{body}");

    let (status, body) = local_call_body(
        app.clone(),
        "POST",
        Some("alice"),
        "/api/sync/worktree/start",
        Some(r#"{"taskId":"TASK-1","sessionId":"studio-x","actor":"alice"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    let _ = std::fs::remove_dir_all(&root);
}

// ---- HDB-325 gated statistics endpoints ----

/// HDB-325 focal (goldfish correction): the Studio statistics
/// endpoints (`GET /api/work/statistics` and
/// `GET /api/work/statistics/collection`) under the hosted gate.
///
/// Executed through the public gated router:
/// - no credentials: the guard rejects with 401 before any handler
///   runs, on both endpoints, without leaking corpus data;
/// - a verified principal of another account (carol): uniform 404
///   from the guard's tenant check, no corpus data;
/// - alice (ReadWorkItem on TASK-1 only, per LOCAL_GATE_POLICY):
///   summary and collection cover only the visible corpus — total
///   1, buckets count TASK-1 alone, no withheld id (TASK-2/10/12)
///   or title anywhere in the served bodies;
/// - `?actor=<foreign>` changes nothing: the calculation runs
///   against the verified principal (served `principal` stays the
///   alice subject HRN, bodies identical with and without it).
///
/// Declared, not executed here: the handlers' own no-context
/// branch (`error_response(NOT_FOUND, "task not found")` in
/// `get_work_statistics` / `get_work_statistics_collection`,
/// local_api.rs) is defense in depth for compositions without
/// the guard; through `router()` the guard answers first (401
/// unauthenticated, 404 tenant mismatch), so that exact body is
/// unreachable via the public surface and is asserted by code
/// inspection, not by this test.
#[tokio::test]
async fn hdb325_work_statistics_gated_scopes_corpus_and_ignores_actor_param() {
    use hodei_boards::hosted::{HostedGate, TrustedScope};
    use hodei_boards::interfaces::local_api::{router as local_router, LocalApiState};
    use std::net::IpAddr;

    let root = copy_fixture("work-statistics-gated");
    let project = ProjectContext::open(&root).expect("fixture project copy");
    let scope =
        TrustedScope::new("acme", None, source_hrn("acme", "src-main")).expect("trusted scope");
    let authorizer = Arc::new(HostedAuthorizer::new(effective(
        "local-rev1",
        LOCAL_GATE_POLICY,
    )));
    let gate = Arc::new(HostedGate::new(
        Arc::new(TestAuthenticator),
        authorizer,
        scope,
    ));
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
        .with_hosted_gate(gate);
    let app = local_router(state);

    let summary_uri = "/api/work/statistics";
    let collection_uri = "/api/work/statistics/collection?status=To%20Do";

    // No credentials: 401 at the guard on both endpoints.
    for uri in [summary_uri, collection_uri] {
        let (status, body) = local_call(app.clone(), "GET", None, uri).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{uri}: {body}");
        assert!(!body.contains("TASK-1"), "{uri}: {body}");
        assert!(!body.contains("Alpha"), "{uri}: {body}");
    }

    // Verified principal of another account: uniform 404, no data.
    for uri in [summary_uri, collection_uri] {
        let (status, body) = local_call(app.clone(), "GET", Some("carol"), uri).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{uri}: {body}");
        assert!(!body.contains("TASK-1"), "{uri}: {body}");
        assert!(!body.contains("Alpha"), "{uri}: {body}");
    }

    // Alice sees only TASK-1 (To Do, assignee ana, High, no deps).
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), summary_uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let summary: serde_json::Value = serde_json::from_str(&body).expect("summary json");
    assert_eq!(
        summary["principal"],
        serde_json::json!("hrn:hodei:iam:global:acme:User/alice"),
        "{body}"
    );
    assert_eq!(summary["total"], serde_json::json!(1), "{body}");
    let bucket_count = |section: &str, key: &str| -> serde_json::Value {
        summary[section]
            .as_array()
            .expect("section array")
            .iter()
            .find(|entry| entry["key"] == serde_json::json!(key))
            .map(|entry| entry["count"].clone())
            .unwrap_or(serde_json::Value::Null)
    };
    assert_eq!(bucket_count("statuses", "To Do"), serde_json::json!(1));
    assert_eq!(bucket_count("statuses", "In Progress"), serde_json::json!(0));
    assert_eq!(bucket_count("statuses", "Done"), serde_json::json!(0));
    assert_eq!(bucket_count("assignees", "ana"), serde_json::json!(1));
    assert_eq!(bucket_count("assignees", "bruno"), serde_json::Value::Null);
    assert_eq!(bucket_count("priorities", "High"), serde_json::json!(1));
    assert_eq!(bucket_count("priorities", "Medium"), serde_json::json!(0));
    assert_eq!(bucket_count("priorities", "Low"), serde_json::json!(0));
    assert!(
        summary["attention"].as_array().expect("attention").is_empty(),
        "{body}"
    );
    for withheld in ["TASK-2", "TASK-10", "TASK-12", "Beta", "Gamma", "Delta", "bruno"] {
        assert!(!body.contains(withheld), "summary leaks {withheld}: {body}");
    }

    // A foreign ?actor= moves nothing: identical summary, and the
    // served principal is still the verified alice subject.
    let (status, foreign_body) =
        local_call(app.clone(), "GET", Some("alice"), "/api/work/statistics?actor=bruno").await;
    assert_eq!(status, StatusCode::OK, "{foreign_body}");
    let foreign: serde_json::Value =
        serde_json::from_str(&foreign_body).expect("foreign summary json");
    assert_eq!(foreign, summary, "foreign actor param must not move the calculation");

    // Explained collection over the visible corpus only.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), collection_uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let collection: serde_json::Value = serde_json::from_str(&body).expect("collection json");
    assert_eq!(collection["total"], serde_json::json!(1), "{body}");
    assert_eq!(
        collection["principal"],
        serde_json::json!("hrn:hodei:iam:global:acme:User/alice"),
        "{body}"
    );
    let ids: Vec<&str> = collection["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["taskId"].as_str().expect("taskId"))
        .collect();
    assert_eq!(ids, ["TASK-1"], "{body}");
    assert_eq!(collection["items"][0]["reason"], serde_json::json!("Estado: To Do"));
    for withheld in ["TASK-2", "TASK-10", "TASK-12", "Beta", "Gamma", "Delta", "bruno"] {
        assert!(!body.contains(withheld), "collection leaks {withheld}: {body}");
    }

    // Foreign actor on the collection: identical served body.
    let (status, foreign_body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/work/statistics/collection?actor=bruno&status=To%20Do",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{foreign_body}");
    let foreign: serde_json::Value =
        serde_json::from_str(&foreign_body).expect("foreign collection json");
    assert_eq!(foreign, collection, "foreign actor param must not move the collection");

    // Blockers of a withheld task: empty collection (the origin
    // label echoes the caller's own parameter; no item serves it).
    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/work/statistics/collection?task=TASK-2",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let hidden: serde_json::Value = serde_json::from_str(&body).expect("hidden collection json");
    assert_eq!(hidden["total"], serde_json::json!(0), "{body}");
    assert!(
        hidden["items"].as_array().expect("items").is_empty(),
        "{body}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// HDB-357 (R11-A): the board summary counts only the visible
/// subset (authorization before counting), a principal of another
/// account learns no counts at all, and an unauthenticated request
/// fails closed at the guard before any handler runs.
#[tokio::test]
async fn board_summary_counts_only_visible_subset_and_hides_rest() {
    let root = copy_fixture("board-summary");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY, "board-summary");

    // Alice reads the source but only TASK-1, doc-1 and decision-1:
    // every number below is computed over exactly that subset.
    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/board/summary").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let summary: serde_json::Value = serde_json::from_str(&body).expect("summary json");
    assert_eq!(summary["counts"]["tasks"]["active"], serde_json::json!(1), "{body}");
    assert_eq!(summary["counts"]["tasks"]["open"], serde_json::json!(1), "{body}");
    assert_eq!(summary["counts"]["tasks"]["terminal"], serde_json::json!(0), "{body}");
    // The archived TASK-3 is withheld: it moves no count.
    assert_eq!(summary["counts"]["tasks"]["archived"], serde_json::json!(0), "{body}");
    assert_eq!(summary["counts"]["documents"]["active"], serde_json::json!(1), "{body}");
    assert_eq!(summary["counts"]["decisions"]["active"], serde_json::json!(1), "{body}");
    assert_eq!(
        summary["facets"]["assignees"],
        serde_json::json!([{"name": "ana", "count": 1}]),
        "{body}"
    );
    assert_eq!(summary["partial"], serde_json::json!(false), "{body}");
    assert!(
        summary["project"]["source"].as_str().is_some_and(|s| s.contains("src-main")),
        "{body}"
    );
    assert!(!body.contains("Beta") && !body.contains("TASK-2") && !body.contains("bruno"), "{body}");

    // Cross-account principal: uniform 404, no counts, no existence hint.
    let (status, body) = local_call(app.clone(), "GET", Some("carol"), "/api/board/summary").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("active"), "{body}");

    // No ReadSource at all (bob under this policy): denied before counting.
    let (status, body) = local_call(app.clone(), "GET", Some("bob"), "/api/board/summary").await;
    assert_ne!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("\"counts\""), "{body}");

    // No credentials: fail-closed at the guard.
    let (status, _) = local_call(app.clone(), "GET", None, "/api/board/summary").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let _ = std::fs::remove_dir_all(&root);
}

/// HDB-359 (R11-C): card pages authorize before counting and
/// projecting — alice's board universe is exactly the visible
/// TASK-1, her history is empty (the terminal and archived records
/// are withheld and move no total), a cross-account principal gets
/// a uniform 404, and no-ReadSource gets no page at all.
#[tokio::test]
async fn board_cards_count_only_visible_subset_and_hide_rest() {
    let root = copy_fixture("board-cards");
    let app = gated_local_app(&root, LOCAL_GATE_POLICY, "board-cards");

    let (status, body) = local_call(app.clone(), "GET", Some("alice"), "/api/board/cards").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let page: serde_json::Value = serde_json::from_str(&body).expect("card page json");
    assert_eq!(page["totalVisible"], serde_json::json!(1), "{body}");
    assert_eq!(page["items"][0]["taskRef"]["id"], serde_json::json!("TASK-1"), "{body}");
    assert!(!body.contains("Beta") && !body.contains("Gamma") && !body.contains("TASK-2"), "{body}");

    let (status, body) = local_call(
        app.clone(),
        "GET",
        Some("alice"),
        "/api/history/tasks?scope=all",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let page: serde_json::Value = serde_json::from_str(&body).expect("history page json");
    assert_eq!(page["totalVisible"], serde_json::json!(0), "{body}");
    assert_eq!(page["items"].as_array().expect("items").len(), 0, "{body}");
    assert!(!body.contains("Archived") && !body.contains("TASK-3") && !body.contains("TASK-10"), "{body}");

    // Cross-account principal: uniform 404, no totals.
    let (status, body) = local_call(app.clone(), "GET", Some("carol"), "/api/board/cards").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("totalVisible"), "{body}");
    let (status, body) = local_call(app.clone(), "GET", Some("carol"), "/api/history/tasks").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("totalVisible"), "{body}");

    // No ReadSource at all (bob under this policy): denied before counting.
    let (status, body) = local_call(app.clone(), "GET", Some("bob"), "/api/board/cards").await;
    assert_ne!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("totalVisible"), "{body}");

    let _ = std::fs::remove_dir_all(&root);
}
