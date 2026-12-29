//! Local API lifecycle tests: initialization, adoption, create locks,
//! watcher and websocket events, and the archive/restore/delete round trip.

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn the_websocket_reports_external_edits_and_survives_a_reconnection() {
    let root = fixture_root();
    let state = state_for(&root);
    // HDB-307 AC4: keep the shutdown handle and join it at the end.
    let watcher = spawn_watcher(state.clone());
    let address = start_server(state.clone()).await;

    let mut socket = connect(address).await;
    let first_loading = next_text(&mut socket).await;
    assert!(first_loading.contains("loading"), "{first_loading}");
    let second_loading = next_text(&mut socket).await;
    assert!(second_loading.contains("loading"), "{second_loading}");
    let loaded = next_text(&mut socket).await;
    assert!(loaded.contains("loaded"), "{loaded}");

    let task_file = root
        .join("backlog")
        .join("tasks")
        .join("task-1 - External.md");
    std::fs::write(
        &task_file,
        "---\nid: task-1\nstatus: To Do\ncreated_date: 2026-01-01\n---\n\nExternal edit\n",
    )
    .expect("external task");
    let event = next_text(&mut socket).await;
    assert!(event.contains("tasks-updated"), "{event}");

    socket.close(None).await.ok();
    drop(socket);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(state.connection_count(), 0);

    let mut socket = connect(address).await;
    let loaded = next_text(&mut socket).await;
    assert!(loaded.contains("loaded"), "{loaded}");
    assert!(next_text_within(&mut socket, Duration::from_millis(250))
        .await
        .is_none());
    assert_eq!(state.connection_count(), 1);

    std::fs::write(
        &task_file,
        "---\nid: task-1\nstatus: In Progress\ncreated_date: 2026-01-01\n---\n\nSecond external edit\n",
    )
    .expect("external task");
    let event = next_text(&mut socket).await;
    assert!(event.contains("tasks-updated"), "{event}");
    assert_eq!(state.connection_count(), 1);

    let (status, _, body) = request(
        address,
        "PUT",
        "/api/config",
        Some(r#"{"defaultStatus":"In Progress"}"#),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let event = next_text(&mut socket).await;
    assert!(event.contains("config-updated"), "{event}");

    state.request_watcher_stop();
    watcher.join().expect("watcher joined");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_local_mutation_emits_one_tasks_updated_event() {
    let root = fixture_root();
    let state = state_for(&root);
    let watcher = spawn_watcher(state.clone());
    let address = start_server(state.clone()).await;
    let mut socket = connect(address).await;
    let first_loading = next_text(&mut socket).await;
    assert!(first_loading.contains("loading"), "{first_loading}");
    let second_loading = next_text(&mut socket).await;
    assert!(second_loading.contains("loading"), "{second_loading}");
    let loaded = next_text(&mut socket).await;
    assert!(loaded.contains("loaded"), "{loaded}");

    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"One event"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let event = next_text(&mut socket).await;
    assert!(event.contains("tasks-updated"), "{event}");
    // A local write wakes the watcher once and the poll that follows finds no
    // further change, so no duplicate event may arrive.
    assert!(
        next_text_within(&mut socket, Duration::from_millis(900))
            .await
            .is_none(),
        "a local write produced a duplicate event"
    );
    state.request_watcher_stop();
    watcher.join().expect("watcher joined");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn reads_are_not_blocked_by_a_held_create_lock() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let lock_dir = create_lock_dir(&root);

    let create_address = address;
    let pending = tokio::task::spawn_blocking(move || {
        request(
            create_address,
            "POST",
            "/api/tasks",
            Some(r#"{"title":"Waits on the lock"}"#),
            None,
        )
    });
    tokio::time::sleep(Duration::from_millis(350)).await;
    let started = std::time::Instant::now();
    let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
    let elapsed = started.elapsed();
    assert_eq!(status, 200, "body: {body}");
    assert!(
        elapsed < Duration::from_millis(1000),
        "a held create lock delayed a read for {elapsed:?}"
    );
    assert!(
        !pending.is_finished(),
        "the create request should still wait on the lock"
    );
    std::fs::remove_dir(&lock_dir).expect("release simulated lock");
    let (status, _, body) = pending.await.expect("join create request");
    assert_eq!(status, 201, "body: {body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_create_lock_is_reclaimed_after_the_stale_interval() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let lock_dir = create_lock_dir(&root);
    let file = std::fs::File::open(&lock_dir).expect("open lock dir");
    file.set_modified(std::time::SystemTime::now() - Duration::from_secs(25))
        .expect("age lock dir");
    drop(file);
    let started = std::time::Instant::now();
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"Reclaims a stale lock"}"#),
        None,
    );
    assert_eq!(status, 201, "body: {body}");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "stale create lock recovery took {:?}",
        started.elapsed()
    );
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn init_validates_the_name_and_reports_an_initialized_project() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(address, "POST", "/api/init", Some("{}"), None);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Project name is required"), "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/init",
        Some(r#"{"projectName":"Again"}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Project is already initialized"), "{body}");
    std::fs::remove_dir_all(&root).ok();

    let fresh = std::env::temp_dir().join(format!(
        "hodei-boards-api-init-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&fresh).expect("fresh root");
    let state = LocalApiState::uninitialized(
        fresh.clone(),
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let address = start_server(state).await;
    let (status, _, body) = request(address, "GET", "/api/status", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"initialized\":false"), "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/init",
        Some(r#"{"projectName":"Fresh","filesystemOnly":true}"#),
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"success\":true"), "{body}");
    let (status, _, body) = request(address, "GET", "/api/config", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"projectName\":\"Fresh\""), "{body}");
    std::fs::remove_dir_all(&fresh).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn watcher_ignores_touches_and_idempotent_config_writes() {
    let root = fixture_root();
    let state = state_for(&root);
    let watcher = spawn_watcher(state.clone());
    let address = start_server(state.clone()).await;
    let mut socket = connect(address).await;
    let _ = next_text(&mut socket).await;
    let _ = next_text(&mut socket).await;
    let loaded = next_text(&mut socket).await;
    assert!(loaded.contains("loaded"), "{loaded}");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"Watched"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let task_event = next_text(&mut socket).await;
    assert!(task_event.contains("tasks-updated"), "{task_event}");

    let task_file = std::fs::read_dir(root.join("backlog").join("tasks"))
        .expect("tasks dir")
        .flatten()
        .map(|entry| entry.path())
        .next()
        .expect("task file");
    let content = std::fs::read(&task_file).expect("task content");
    std::fs::write(&task_file, &content).expect("touch rewrite");
    let config_path = root.join("backlog").join("config.yml");
    let config_content = std::fs::read(&config_path).expect("config content");
    std::fs::write(&config_path, &config_content).expect("config rewrite");
    assert!(
        next_text_within(&mut socket, Duration::from_millis(700))
            .await
            .is_none(),
        "a touch or identical rewrite emitted a spurious event"
    );

    for _ in 0..2 {
        let (status, _, body) = request(
            address,
            "PUT",
            "/api/config",
            Some(r#"{"defaultStatus":"In Progress"}"#),
            None,
        );
        assert_eq!(status, 200, "{body}");
    }
    let event = next_text(&mut socket).await;
    assert!(event.contains("config-updated"), "{event}");
    assert!(
        next_text_within(&mut socket, Duration::from_millis(700))
            .await
            .is_none(),
        "a repeated idempotent config write emitted a second event"
    );
    state.request_watcher_stop();
    watcher.join().expect("watcher joined");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn uninitialized_server_serves_the_shell_and_creates_a_usable_project() {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-api-uninitialized-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&root).expect("fresh root");
    let state = LocalApiState::uninitialized(
        root.clone(),
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let address = start_server(state).await;

    let (status, content_type, _) = request(address, "GET", "/", None, None);
    assert_eq!(status, 200);
    assert!(content_type.starts_with("text/html"), "{content_type}");
    let (status, _, body) = request(address, "GET", "/api/version", None, None);
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = request(address, "GET", "/api/status", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"initialized\":false"), "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body.trim(), "[]", "{body}");

    let (status, _, body) = request(
        address,
        "POST",
        "/api/init",
        Some(r#"{"projectName":"Fresh","filesystemOnly":true}"#),
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"success\":true"), "{body}");
    let (status, _, body) = request(address, "GET", "/api/status", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"initialized\":true"), "{body}");

    // The created project is usable without the CLI: a task created
    // through the API lists with its readiness verdict.
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"First Task"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
    assert_eq!(status, 200, "{body}");
    let tasks = serde_json::from_str::<serde_json::Value>(&body).expect("list json");
    let created = tasks
        .as_array()
        .expect("task array")
        .iter()
        .find(|task| task["title"] == "First Task")
        .unwrap_or_else(|| panic!("created task missing: {body}"));
    assert_eq!(created["isReady"], serde_json::json!(true), "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_created_externally_is_adopted_by_status_without_a_restart() {
    use hodei_boards_backlog::project::{initialize_project, InitOptions};

    let root = std::env::temp_dir().join(format!(
        "hodei-boards-api-external-init-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or_default()
    ));
    std::fs::create_dir_all(&root).expect("fresh root");
    let state = LocalApiState::uninitialized(
        root.clone(),
        DEFAULT_HOSTNAME,
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    );
    let address = start_server(state).await;

    let (status, _, body) = request(address, "GET", "/api/status", None, None);
    assert_eq!(status, 200, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("status json");
    assert_eq!(parsed["initialized"], serde_json::json!(false), "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body.trim(), "[]", "{body}");

    // The project appears outside the server (the CLI init path).
    initialize_project(
        &root,
        &InitOptions {
            project_name: "External".to_string(),
            no_git: true,
            ..Default::default()
        },
    )
    .expect("external init");

    // The wizard submit now refuses instead of initializing over it.
    let (status, _, body) = request(
        address,
        "POST",
        "/api/init",
        Some(r#"{"projectName":"Late","filesystemOnly":true}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Project is already initialized"), "{body}");

    // Status adopts the external project: the flag and the board
    // behind it are real, not a flipped boolean.
    let (status, _, body) = request(address, "GET", "/api/status", None, None);
    assert_eq!(status, 200, "{body}");
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("status json");
    assert_eq!(parsed["initialized"], serde_json::json!(true), "{body}");
    assert_eq!(
        parsed["backlogDirectory"],
        serde_json::json!("backlog"),
        "{body}"
    );
    let (status, _, body) = request(address, "GET", "/api/config", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"projectName\":\"External\""), "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"Adopted Task"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Adopted Task"), "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn archived_task_document_and_decision_restore_and_delete_round_trip() {
    let root = fixture_root();
    let backlog = root.join("backlog");
    std::fs::create_dir_all(backlog.join("archive").join("tasks")).expect("archive tasks dir");
    std::fs::create_dir_all(backlog.join("archive").join("docs")).expect("archive docs dir");
    std::fs::create_dir_all(backlog.join("archive").join("decisions"))
        .expect("archive decisions dir");
    std::fs::create_dir_all(backlog.join("archive").join("milestones"))
        .expect("archive milestones dir");
    std::fs::create_dir_all(backlog.join("milestones")).expect("milestones dir");
    let state = state_for(&root);
    let address = start_server(state).await;
    let id_of = |body: &str| -> String {
        serde_json::from_str::<serde_json::Value>(body).expect("json body")["id"]
            .as_str()
            .expect("record id")
            .to_string()
    };
    let archived_ids = |path: &str, address: SocketAddr| -> Vec<String> {
        let (status, _, body) = request(address, "GET", path, None, None);
        assert_eq!(status, 200, "{path}: {body}");
        serde_json::from_str::<serde_json::Value>(&body)
            .expect("archived json")
            .as_array()
            .expect("archived array")
            .iter()
            .map(|record| record["id"].as_str().expect("archived id").to_string())
            .collect()
    };

    // Task: archive lists it as archived, restore brings it back,
    // and only an archived task can be deleted.
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"Trash Task"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let task_id = id_of(&body);
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/tasks/{task_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 400, "restore of an active task: {body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/tasks/{task_id}/delete"),
        None,
        None,
    );
    assert_eq!(status, 400, "delete of an active task: {body}");
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/tasks/{task_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        archived_ids("/api/tasks/archived", address),
        vec![task_id.clone()]
    );
    let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(
        !body.contains(&task_id),
        "archived task off the board: {body}"
    );
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/tasks/{task_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(archived_ids("/api/tasks/archived", address).is_empty());
    let (status, _, body) = request(address, "GET", &format!("/api/tasks/{task_id}"), None, None);
    assert_eq!(status, 200, "{body}");
    assert_eq!(body.contains(&task_id), true, "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/tasks/{task_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/tasks/{task_id}/delete"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(archived_ids("/api/tasks/archived", address).is_empty());
    let (status, _, body) = request(address, "GET", &format!("/api/tasks/{task_id}"), None, None);
    assert_eq!(status, 404, "deleted task is gone: {body}");

    // Document: same round trip.
    let (status, _, body) = request(
        address,
        "POST",
        "/api/docs",
        Some(r#"{"title":"Trash Guide"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let doc_id = id_of(&body);
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/docs/{doc_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 400, "restore of an active document: {body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/docs/{doc_id}/delete"),
        None,
        None,
    );
    assert_eq!(status, 400, "delete of an active document: {body}");
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/docs/{doc_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        archived_ids("/api/docs/archived", address),
        vec![doc_id.clone()]
    );
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/docs/{doc_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(archived_ids("/api/docs/archived", address).is_empty());
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/docs/{doc_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/docs/{doc_id}/delete"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(archived_ids("/api/docs/archived", address).is_empty());
    let (status, _, body) = request(address, "GET", &format!("/api/docs/{doc_id}"), None, None);
    assert_eq!(status, 404, "deleted document is gone: {body}");

    // Decision: same round trip.
    let (status, _, body) = request(
        address,
        "POST",
        "/api/decisions",
        Some(r#"{"title":"Trash Choice"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let decision_id = id_of(&body);
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/decisions/{decision_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 400, "restore of an active decision: {body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/decisions/{decision_id}/delete"),
        None,
        None,
    );
    assert_eq!(status, 400, "delete of an active decision: {body}");
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/decisions/{decision_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        archived_ids("/api/decisions/archived", address),
        vec![decision_id.clone()]
    );
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/decisions/{decision_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(archived_ids("/api/decisions/archived", address).is_empty());
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/decisions/{decision_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/decisions/{decision_id}/delete"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(archived_ids("/api/decisions/archived", address).is_empty());
    let (status, _, body) = request(
        address,
        "GET",
        &format!("/api/decisions/{decision_id}"),
        None,
        None,
    );
    assert_eq!(status, 404, "deleted decision is gone: {body}");

    // Milestone: restore round trip through the existing DELETE.
    let (status, _, body) = request(
        address,
        "POST",
        "/api/milestones",
        Some(r#"{"title":"Trash Milestone"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let milestone_id = id_of(&body);
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/milestones/{milestone_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 400, "restore of an active milestone: {body}");
    assert!(body.contains("is not archived"), "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/milestones/{milestone_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        archived_ids("/api/milestones/archived", address),
        vec![milestone_id.clone()]
    );
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/milestones/{milestone_id}/restore"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(archived_ids("/api/milestones/archived", address).is_empty());
    let (status, _, body) = request(
        address,
        "GET",
        &format!("/api/milestones/{milestone_id}"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/milestones/{milestone_id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/milestones/{milestone_id}"),
        None,
        None,
    );
    assert_eq!(status, 200, "delete of an archived milestone: {body}");
    assert!(archived_ids("/api/milestones/archived", address).is_empty());
    let (status, _, body) = request(
        address,
        "GET",
        &format!("/api/milestones/{milestone_id}"),
        None,
        None,
    );
    assert_eq!(status, 404, "deleted milestone is gone: {body}");

    // Missing records answer not-found on all three new actions.
    let (status, _, body) = request(address, "POST", "/api/tasks/TASK-999/restore", None, None);
    assert_eq!(status, 404, "{body}");
    let (status, _, body) = request(address, "DELETE", "/api/tasks/TASK-999/delete", None, None);
    assert_eq!(status, 404, "{body}");
    let (status, _, body) = request(address, "POST", "/api/docs/DOC-999/restore", None, None);
    assert_eq!(status, 404, "{body}");
    let (status, _, body) = request(address, "DELETE", "/api/docs/DOC-999/delete", None, None);
    assert_eq!(status, 404, "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/decisions/DEC-999/restore",
        None,
        None,
    );
    assert_eq!(status, 404, "{body}");
    let (status, _, body) = request(
        address,
        "DELETE",
        "/api/decisions/DEC-999/delete",
        None,
        None,
    );
    assert_eq!(status, 404, "{body}");
    let (status, _, body) = request(address, "POST", "/api/milestones/m-999/restore", None, None);
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("Milestone not found"), "{body}");

    std::fs::remove_dir_all(&root).ok();
}
