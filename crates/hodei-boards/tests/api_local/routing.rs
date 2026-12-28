//! Local API routing tests: authority guard, page fallback, unknown
//! route matrix, assets and project-file boundaries.

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn rejects_requests_from_an_untrusted_authority() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(address, "GET", "/api/tasks", None, Some("evil.example.com"));
    assert_eq!(status, 403, "body: {body}");
    let (status, _, _) = request(address, "GET", "/api/tasks", None, Some("127.0.0.1"));
    assert_eq!(status, 200);
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_project_file_stays_inside_the_project() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "GET",
        "/api/project-file?path=../outside.txt",
        None,
        None,
    );
    assert_eq!(status, 404, "{body}");
    assert!(!body.contains("root"), "{body}");
    let (status, _, body) = request(
        address,
        "GET",
        "/api/project-file?path=backlog/config.yml",
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("project_name"), "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_single_page_fallback_serves_html() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, content_type, _) = request(address, "GET", "/tasks", None, None);
    assert_eq!(status, 200);
    assert!(content_type.starts_with("text/html"), "{content_type}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn the_project_file_boundary_rejects_escapes_and_reports_missing() {
    let root = fixture_root();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            "/etc/passwd",
            root.join("backlog").join("docs").join("escape-link.md"),
        )
        .expect("symlink");
        std::os::unix::fs::symlink(
            root.join("missing-target.md"),
            root.join("backlog").join("docs").join("broken-link.md"),
        )
        .expect("broken symlink");
    }
    std::fs::write(root.join("outside.txt"), "outside secret").expect("outside");
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "GET",
        "/api/project-file?path=backlog/docs/escape-link.md",
        None,
        None,
    );
    assert_eq!(status, 403, "body: {body}");
    assert!(body.contains("outside the project folder"), "{body}");
    assert!(
        !body.contains("root:"),
        "the response leaked file content: {body}"
    );
    let (status, _, _) = request(
        address,
        "GET",
        "/api/project-file?path=backlog/docs/broken-link.md",
        None,
        None,
    );
    assert_eq!(status, 404);
    let (status, _, body) = request(
        address,
        "GET",
        "/api/project-file?path=/etc/passwd",
        None,
        None,
    );
    assert_eq!(status, 403, "body: {body}");
    assert!(
        !body.contains("root:"),
        "the response leaked file content: {body}"
    );
    let (status, _, _) = request(
        address,
        "GET",
        "/api/project-file?path=../outside.txt",
        None,
        None,
    );
    assert_eq!(status, 404);
    let (status, _, body) = request(
        address,
        "GET",
        "/api/project-file?path=backlog/../backlog/config.yml",
        None,
        None,
    );
    assert_eq!(status, 200, "body: {body}");
    let (status, _, _) = request(
        address,
        "GET",
        "/api/project-file?path=backlog/tasks",
        None,
        None,
    );
    assert_eq!(status, 422);
    // An unknown extensionless page address serves the shell
    // (HDB-65) so the client can show its not-found view.
    let (status, content_type, body) = request(address, "GET", "/nope", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(content_type.starts_with("text/html"), "{content_type}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn assets_are_served_from_the_project_assets_folder() {
    let root = fixture_root();
    let assets = root.join("backlog").join("assets");
    std::fs::create_dir_all(assets.join("sub")).expect("assets dir");
    std::fs::write(assets.join("logo.txt"), "asset-body").expect("logo");
    std::fs::write(assets.join("sub").join("x.svg"), "<svg/>").expect("svg");
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, content_type, body) = request(address, "GET", "/assets/logo.txt", None, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(content_type, "text/plain");
    assert_eq!(body, "asset-body");
    let (status, content_type, _) = request(address, "GET", "/assets/sub/x.svg", None, None);
    assert_eq!(status, 200);
    assert_eq!(content_type, "image/svg+xml");
    let (status, content_type, body) =
        request(address, "GET", "/assets/sub/../logo.txt", None, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(content_type, "text/plain");
    assert_eq!(body, "asset-body");
    let (status, _, body) = request(address, "GET", "/assets/missing.txt", None, None);
    assert_eq!(status, 404, "{body}");
    assert_eq!(body, "Not Found");
    let (status, content_type, _) = request(address, "GET", "/assets/..%2Fconfig.yml", None, None);
    assert_eq!(status, 404);
    assert_eq!(content_type, "text/plain;charset=utf-8");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn open_in_editor_validates_the_project_file_boundary() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/project-file/open-in-editor",
        Some(r#"{"path":"."}"#),
        None,
    );
    assert_eq!(status, 403, "{body}");
    assert!(body.contains(". is outside the project folder."), "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/project-file/open-in-editor",
        Some(r#"{"path":"missing.txt"}"#),
        None,
    );
    assert_eq!(status, 404, "{body}");
    assert!(
        body.contains("missing.txt is not in this checkout."),
        "{body}"
    );
    let (status, _, body) = request(
        address,
        "POST",
        "/api/document-files/open-in-editor?path=..%2Fconfig.yml",
        None,
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("Provide an exact Markdown path relative to the Docs folder."),
        "{body}"
    );
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn method_and_error_shapes_follow_the_oracle() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, content_type, body) = request(address, "GET", "/api/init", None, None);
    assert_eq!(status, 404, "{body}");
    assert_eq!(content_type, "text/plain;charset=utf-8");
    assert_eq!(body, "Not Found");
    let (status, _, body) = request(address, "POST", "/api/version", None, None);
    assert_eq!(status, 404);
    assert_eq!(body, "Not Found");
    let (status, _, body) = request(address, "HEAD", "/api/tasks", None, None);
    assert_eq!(status, 404);
    assert!(body.is_empty());

    for body in [r#"{"title":5}"#, "null", "notjson"] {
        let (status, _, response) = request(address, "POST", "/api/milestones", Some(body), None);
        assert_eq!(status, 500, "{body}: {response}");
        assert_eq!(
            response, r#"{"error":"Failed to create milestone"}"#,
            "{body}"
        );
    }
    for body in ["[]", "{}", r#"{"title":null}"#] {
        let (status, _, response) = request(address, "POST", "/api/milestones", Some(body), None);
        assert_eq!(status, 400, "{body}: {response}");
        assert!(
            response.contains("Milestone title is required"),
            "{response}"
        );
    }
    std::fs::remove_dir_all(&root).ok();

    let root = fixture_root();
    let state = LocalApiState::uninitialized(
        root.clone(),
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let address = start_server(state).await;
    let (status, _, body) = request(address, "POST", "/api/init", Some("null"), None);
    assert_eq!(status, 500, "{body}");
    assert!(
        body.contains("null is not an object (evaluating 'X.projectName')"),
        "{body}"
    );
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn open_project_answers_ok_in_single_and_workspace_modes() {
    use hodei_boards::interfaces::local_api::{workspace_router, WorkspaceApiState};
    use hodei_boards_backlog::config::BacklogConfig;
    use hodei_boards_backlog::project::ConfigLocation;
    use hodei_boards_backlog::workspace::WorkspaceProject;
    use std::collections::HashMap;

    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(address, "POST", "/api/open", None, None);
    assert_eq!(status, 200, "{body}");

    // Workspace mode nests the same project router under
    // `/projects/{id}`, so the client's open call lands there too.
    let manifest = root.join("backlog-workspace.yml");
    std::fs::write(&manifest, "projects:\n  alpha: {path: .}\n").expect("manifest");
    let mut alpha_state = state_for(&root);
    alpha_state.mark_workspace_project("alpha".to_string(), manifest.clone());
    let records_context = ProjectContext {
        root: root.clone(),
        backlog_dir_name: "records".to_string(),
        backlog_path: root.join("records"),
        config_path: manifest.clone(),
        config_source: ConfigLocation::Folder,
        config: BacklogConfig::default(),
        config_written: false,
        checkout: None,
    };
    let records_state = LocalApiState::new(
        records_context,
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let mut states: HashMap<String, LocalApiState> = HashMap::new();
    states.insert("alpha".to_string(), alpha_state);
    let ws_state = WorkspaceApiState::new(
        manifest,
        "records".to_string(),
        vec![WorkspaceProject {
            id: "alpha".to_string(),
            path: root.clone(),
            name: None,
            error: None,
        }],
        states,
        records_state,
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("listener");
    let ws_address = listener.local_addr().expect("address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, workspace_router(ws_state)).await;
    });
    let (status, _, body) = request(ws_address, "POST", "/projects/alpha/api/open", None, None);
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = request(ws_address, "GET", "/projects/alpha/api/tasks", None, None);
    assert_eq!(status, 200, "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn unknown_page_routes_serve_the_shell_while_api_and_files_stay_404() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;

    let (status, _, shell) = request(address, "GET", "/", None, None);
    assert_eq!(status, 200);
    for path in [
        "/board",
        "/tasks",
        "/documentation",
        "/my-work",
        "/archived",
    ] {
        let (status, content_type, body) = request(address, "GET", path, None, None);
        assert_eq!(status, 200, "{path}: {body}");
        assert!(
            content_type.starts_with("text/html"),
            "{path}: {content_type}"
        );
        assert_eq!(body, shell, "{path} must serve the shell");
    }
    // Unknown extensionless pages (HDB-65): shell with 200 so the
    // client reaches its not-found view with a way back to Tasks.
    for path in ["/docs", "/needs-feedback", "/inventada/profunda"] {
        let (status, content_type, body) = request(address, "GET", path, None, None);
        assert_eq!(status, 200, "{path}: {body}");
        assert!(
            content_type.starts_with("text/html"),
            "{path}: {content_type}"
        );
        assert_eq!(body, shell, "{path} must serve the shell");
    }
    // Unknown API addresses keep a JSON 404.
    for path in ["/api/nope", "/api/inventada"] {
        let (status, content_type, body) = request(address, "GET", path, None, None);
        assert_eq!(status, 404, "{path}: {body}");
        assert!(
            content_type.starts_with("application/json"),
            "{path}: {content_type}"
        );
        assert_eq!(body, r#"{"error":"Not Found"}"#, "{path}");
    }
    // Unknown files keep the plain-text 404.
    for path in [
        "/chunk-inventado.js",
        "/favicon-inventado.png",
        "/info.json",
    ] {
        let (status, content_type, body) = request(address, "GET", path, None, None);
        assert_eq!(status, 404, "{path}: {body}");
        assert_eq!(content_type, "text/plain;charset=utf-8", "{path}");
        assert_eq!(body, "Not Found", "{path}");
    }
    // Only GET serves the shell for an unknown page.
    let (status, _, body) = request(address, "POST", "/inventada", None, None);
    assert_eq!(status, 404, "{body}");
    assert_eq!(body, "Not Found");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn workspace_unknown_routes_follow_the_same_page_api_and_file_matrix() {
    use hodei_boards::interfaces::local_api::{workspace_router, WorkspaceApiState};
    use hodei_boards_backlog::config::BacklogConfig;
    use hodei_boards_backlog::project::ConfigLocation;
    use hodei_boards_backlog::workspace::WorkspaceProject;
    use std::collections::HashMap;

    let root = fixture_root();
    let manifest = root.join("backlog-workspace.yml");
    std::fs::write(&manifest, "projects:\n  alpha: {path: .}\n").expect("manifest");
    let mut alpha_state = state_for(&root);
    alpha_state.mark_workspace_project("alpha".to_string(), manifest.clone());
    let records_context = ProjectContext {
        root: root.clone(),
        backlog_dir_name: "records".to_string(),
        backlog_path: root.join("records"),
        config_path: manifest.clone(),
        config_source: ConfigLocation::Folder,
        config: BacklogConfig::default(),
        config_written: false,
        checkout: None,
    };
    let records_state = LocalApiState::new(
        records_context,
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let mut states: HashMap<String, LocalApiState> = HashMap::new();
    states.insert("alpha".to_string(), alpha_state);
    let ws_state = WorkspaceApiState::new(
        manifest,
        "records".to_string(),
        vec![WorkspaceProject {
            id: "alpha".to_string(),
            path: root.clone(),
            name: None,
            error: None,
        }],
        states,
        records_state,
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("listener");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, workspace_router(ws_state)).await;
    });

    let (status, _, shell) = request(address, "GET", "/projects/alpha/board", None, None);
    assert_eq!(status, 200);
    // Under a known project the nested router answers like the
    // single-project one (HDB-65).
    let (status, content_type, body) =
        request(address, "GET", "/projects/alpha/inventada", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(content_type.starts_with("text/html"), "{content_type}");
    assert_eq!(body, shell);
    let (status, content_type, body) =
        request(address, "GET", "/projects/alpha/api/nope", None, None);
    assert_eq!(status, 404, "{body}");
    assert!(
        content_type.starts_with("application/json"),
        "{content_type}"
    );
    assert_eq!(body, r#"{"error":"Not Found"}"#);
    let (status, _, body) = request(
        address,
        "GET",
        "/projects/alpha/chunk-inventado.js",
        None,
        None,
    );
    assert_eq!(status, 404, "{body}");
    assert_eq!(body, "Not Found");
    let (status, _, body) = request(
        address,
        "GET",
        "/projects/alpha/assets/missing.txt",
        None,
        None,
    );
    assert_eq!(status, 404, "{body}");
    assert_eq!(body, "Not Found");
    // Workspace top level: unknown pages serve the shell, an
    // unknown project id keeps its JSON 404, and the workspace's
    // own /api/* keeps asking for a project.
    let (status, _, body) = request(address, "GET", "/inventada", None, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, shell);
    let (status, content_type, body) =
        request(address, "GET", "/projects/nope/inventada", None, None);
    assert_eq!(status, 404, "{body}");
    assert!(
        content_type.starts_with("application/json"),
        "{content_type}"
    );
    let (status, _, body) = request(address, "GET", "/api/nope", None, None);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("A workspace project is required"), "{body}");
    std::fs::remove_dir_all(&root).ok();
}
