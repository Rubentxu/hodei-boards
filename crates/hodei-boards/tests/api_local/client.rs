//! Local API client contract tests: task, document and milestone CRUD,
//! oracle envelopes, maintenance routes and metadata refresh.

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn serves_the_maintenance_routes_on_an_empty_project() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(address, "GET", "/api/tasks/duplicates", None, None);
    assert_eq!(status, 200, "{body}");
    let plan = serde_json::from_str::<serde_json::Value>(&body).expect("plan json");
    assert_eq!(plan["groups"], serde_json::json!([]), "{body}");
    assert_eq!(plan["repairable"], serde_json::json!(false), "{body}");
    let (status, _, body) = request(address, "POST", "/api/tasks/duplicates", Some("{}"), None);
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("A repair preview fingerprint is required."),
        "{body}"
    );
    let (status, _, body) = request(address, "POST", "/api/tasks/duplicates", None, None);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Unexpected end of JSON input"), "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks/cleanup", None, None);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Missing age parameter"), "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks/cleanup?age=abc", None, None);
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Invalid age parameter"), "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks/cleanup?age=0", None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"count\":0"), "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn maintenance_routes_repair_duplicates_and_clean_up_only_the_previewed_tasks() {
    let root = fixture_root();
    let backlog = root.join("backlog");
    std::fs::create_dir_all(backlog.join("archive").join("tasks")).expect("archive dir");
    let task = |id: &str, title: &str, status: &str, updated: &str| {
        format!(
            "---\nid: {id}\ntitle: {title}\nstatus: {status}\ncreated_date: '{updated}'\nupdated_date: '{updated}'\n---\n\n## Description\n\n{title} refers to TASK-1.\n"
        )
    };
    let alpha = backlog.join("tasks").join("task-1 - Alpha.md");
    let beta = backlog.join("tasks").join("task-01 - Beta.md");
    let beta_text = task("TASK-01", "Beta", "To Do", "2026-01-01T00:00:00Z");
    std::fs::write(
        &alpha,
        task("TASK-1", "Alpha", "To Do", "2026-01-01T00:00:00Z"),
    )
    .expect("alpha");
    std::fs::write(&beta, &beta_text).expect("beta");
    std::fs::write(
        backlog
            .join("archive")
            .join("tasks")
            .join("task-001 - Gamma.md"),
        task("TASK-001", "Gamma", "To Do", "2026-01-01T00:00:00Z"),
    )
    .expect("gamma");
    let done_path = backlog.join("tasks").join("task-2 - Old Done.md");
    let done_text = task("TASK-2", "Old Done", "Done", "2020-01-01T00:00:00Z");
    std::fs::write(&done_path, &done_text).expect("done");
    let state = state_for(&root);
    let address = start_server(state).await;

    let (status, _, body) = request(address, "GET", "/api/tasks/duplicates", None, None);
    assert_eq!(status, 200, "{body}");
    let plan = serde_json::from_str::<serde_json::Value>(&body).expect("plan json");
    assert_eq!(
        plan["groups"].as_array().expect("groups").len(),
        1,
        "{body}"
    );
    assert_eq!(
        plan["groups"][0]["tasks"].as_array().expect("tasks").len(),
        3,
        "{body}"
    );
    assert_eq!(
        plan["changes"].as_array().expect("changes").len(),
        2,
        "{body}"
    );
    assert_eq!(plan["repairable"], serde_json::json!(true), "{body}");
    let fingerprint = plan["fingerprint"]
        .as_str()
        .expect("fingerprint")
        .to_string();
    let changed_source = root.join(plan["changes"][0]["sourcePath"].as_str().expect("source"));
    let changed_text = std::fs::read_to_string(&changed_source).expect("changed source");

    std::fs::write(
        &changed_source,
        format!("{changed_text}\nConcurrent edit\n"),
    )
    .expect("mutate changed source");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks/duplicates",
        Some(&format!(r#"{{"fingerprint":"{fingerprint}"}}"#)),
        None,
    );
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("changed after the preview"), "{body}");
    assert!(
        changed_source.exists(),
        "a stale fingerprint renames nothing"
    );
    assert!(beta.exists(), "a stale fingerprint renames nothing");

    std::fs::write(&changed_source, &changed_text).expect("restore changed source");

    // A planned target taken after the preview also stales the fingerprint:
    // the repair must not fall back to renames nobody previewed.
    let squatter = backlog
        .join("archive")
        .join("tasks")
        .join("task-4 - Gamma.md");
    std::fs::write(
        &squatter,
        task("TASK-4", "Gamma", "To Do", "2026-01-01T00:00:00Z"),
    )
    .expect("squatter");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks/duplicates",
        Some(&format!(r#"{{"fingerprint":"{fingerprint}"}}"#)),
        None,
    );
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("changed after the preview"), "{body}");
    assert!(beta.exists(), "an occupied target renames nothing");
    assert!(
        backlog
            .join("archive")
            .join("tasks")
            .join("task-001 - Gamma.md")
            .exists(),
        "an occupied target renames nothing"
    );
    assert!(
        !backlog.join("tasks").join("task-3 - Beta.md").exists(),
        "no unpreviewed rename is applied"
    );
    std::fs::remove_file(&squatter).expect("remove squatter");

    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks/duplicates",
        Some(&format!(r#"{{"fingerprint":"{fingerprint}"}}"#)),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let result = serde_json::from_str::<serde_json::Value>(&body).expect("repair json");
    assert_eq!(result["repairedFiles"], serde_json::json!(2), "{body}");
    assert_eq!(result["remainingGroups"], serde_json::json!([]), "{body}");

    let (status, _, body) = request(address, "GET", "/api/tasks/cleanup?age=30", None, None);
    assert_eq!(status, 200, "{body}");
    let preview = serde_json::from_str::<serde_json::Value>(&body).expect("preview json");
    assert_eq!(preview["count"], serde_json::json!(1), "{body}");
    assert_eq!(
        preview["tasks"][0]["id"],
        serde_json::json!("TASK-2"),
        "{body}"
    );

    for payload in [r#"{"taskIds":[]}"#, r#"{"taskIds":["TASK-2",1]}"#] {
        let (status, _, body) = request(
            address,
            "POST",
            "/api/tasks/cleanup/execute",
            Some(payload),
            None,
        );
        assert_eq!(status, 400, "{body}");
        assert!(
            body.contains("taskIds must be a non-empty list of task IDs"),
            "{body}"
        );
    }

    std::fs::write(
        &done_path,
        done_text.replacen("status: Done", "status: To Do", 1),
    )
    .expect("reopen done");
    std::fs::write(
        backlog.join("tasks").join("task-4 - Late Done.md"),
        task("TASK-4", "Late Done", "Done", "2020-01-01T00:00:00Z"),
    )
    .expect("late done");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks/cleanup/execute",
        Some(r#"{"taskIds":["TASK-2"]}"#),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let skipped = serde_json::from_str::<serde_json::Value>(&body).expect("skipped json");
    assert_eq!(skipped["movedCount"], serde_json::json!(0), "{body}");
    assert_eq!(skipped["totalCount"], serde_json::json!(1), "{body}");
    assert_eq!(
        skipped["message"],
        serde_json::json!(
            "Skipped task TASK-2: its status is now To Do\nSuccessfully archived 0 of 1 tasks."
        ),
        "{body}"
    );
    assert!(done_path.exists(), "a reopened task stays on the board");
    assert!(
        backlog.join("tasks").join("task-4 - Late Done.md").exists(),
        "a task that became eligible after the preview is not archived"
    );

    std::fs::write(&done_path, &done_text).expect("restore done");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks/cleanup/execute",
        Some(r#"{"taskIds":["TASK-2"]}"#),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let cleaned = serde_json::from_str::<serde_json::Value>(&body).expect("cleaned json");
    assert_eq!(cleaned["success"], serde_json::json!(true), "{body}");
    assert_eq!(cleaned["movedCount"], serde_json::json!(1), "{body}");
    assert_eq!(cleaned["totalCount"], serde_json::json!(1), "{body}");
    assert!(cleaned.get("failedTasks").is_none(), "{body}");
    assert!(!done_path.exists(), "the archived task left the board");
    assert!(
        backlog
            .join("archive")
            .join("tasks")
            .join("task-2 - Old Done.md")
            .exists(),
        "the archived task landed in the archive folder"
    );
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stale_revision_answers_with_a_conflict() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"Created through the local API"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let id = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|value| {
            value
                .get("id")
                .and_then(|id| id.as_str())
                .map(str::to_string)
        })
        .unwrap_or_default();
    assert!(!id.is_empty(), "{body}");
    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some(
            r#"{"title":"Stale edit","expectedRevision":"0000000000000000000000000000000000000000000000000000000000000000"}"#,
        ),
        None,
    );
    assert_eq!(status, 409, "{body}");
    assert!(body.contains("error"), "{body}");
    assert!(body.contains("\"code\":\"TASK_CHANGED\""), "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn milestone_mutations_follow_the_oracle_envelopes() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/milestones",
        Some(r#"{"title":"Release","description":"d","dueDate":"2026-06-30"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let milestone = serde_json::from_str::<serde_json::Value>(&body).expect("milestone json");
    let id = milestone["id"].as_str().expect("milestone id").to_string();
    let (status, _, body) = request(
        address,
        "POST",
        "/api/milestones",
        Some(r#"{"title":"Release"}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("A milestone with this title or ID already exists"),
        "{body}"
    );
    let (status, _, body) = request(
        address,
        "POST",
        &format!("/api/milestones/{id}/archive"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let archived = serde_json::from_str::<serde_json::Value>(&body).expect("archive json");
    assert_eq!(archived["success"], true);
    assert_eq!(archived["milestone"]["title"], "Release");
    assert_eq!(archived["milestone"]["dueDate"], "2026-06-30");
    assert_eq!(archived["milestone"]["description"], "d");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/milestones/missing/archive",
        None,
        None,
    );
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("Milestone not found"), "{body}");
    let (status, _, body) = request(
        address,
        "POST",
        "/api/milestones",
        Some(r#"{"title":"Later"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let later = serde_json::from_str::<serde_json::Value>(&body).expect("later json");
    let later_id = later["id"].as_str().expect("later id").to_string();
    let (status, _, body) = request(
        address,
        "DELETE",
        &format!("/api/milestones/{later_id}"),
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("\"success\":true"), "{body}");
    assert!(body.contains("Cleared milestone"), "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn document_updates_validate_fields_and_first_query_value() {
    let root = fixture_root();
    std::fs::write(
        root.join("backlog").join("docs").join("Plain Note.md"),
        "note",
    )
    .expect("file doc");
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/docs",
        Some(r#"{"title":"Guide"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let document = serde_json::from_str::<serde_json::Value>(&body).expect("doc json");
    let id = document["id"].as_str().expect("doc id").to_string();
    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/docs/{id}"),
        Some(r#"{"bogus":1}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("Provide at least one document field to update."),
        "{body}"
    );
    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/docs/{id}"),
        Some(r#"{"content":5}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("Document content must be a string."),
        "{body}"
    );
    let (status, _, body) = request(
        address,
        "GET",
        "/api/document-files?path=Plain%20Note.md&path=missing.md",
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("Plain Note.md"), "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn put_task_rejects_empty_title_and_reports_cached_last_modified() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"Original"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let task = serde_json::from_str::<serde_json::Value>(&body).expect("task json");
    let id = task["id"].as_str().expect("task id").to_string();
    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some(r#"{"title":"   "}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Title cannot be empty."), "{body}");
    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some(r#"{"title":"Renamed"}"#),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let updated = serde_json::from_str::<serde_json::Value>(&body).expect("updated json");
    assert_eq!(updated["title"], "Renamed");
    assert!(
        updated
            .get("lastModified")
            .and_then(serde_json::Value::as_str)
            .is_some(),
        "{body}"
    );
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_put_from_cold_omits_cached_last_modified_on_the_next_detail() {
    // Control: a cold detail read reports the cached metadata.
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(r#"{"title":"Cold"}"#),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let cold = serde_json::from_str::<serde_json::Value>(&body).expect("task json");
    let cold_id = cold["id"].as_str().expect("task id").to_string();
    let (status, _, body) = request(address, "GET", &format!("/api/tasks/{cold_id}"), None, None);
    assert_eq!(status, 200, "{body}");
    assert!(body.contains("lastModified"), "{body}");
    std::fs::remove_dir_all(&root).ok();

    // A failed update loads the store for the mutation, so the next detail
    // read drops the cached metadata for every task, not only the target.
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let mut ids = Vec::new();
    for title in ["First", "Second"] {
        let (status, _, body) = request(
            address,
            "POST",
            "/api/tasks",
            Some(&format!(r#"{{"title":"{title}"}}"#)),
            None,
        );
        assert_eq!(status, 201, "{body}");
        let task = serde_json::from_str::<serde_json::Value>(&body).expect("task json");
        ids.push(task["id"].as_str().expect("task id").to_string());
    }
    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{}", ids[0]),
        Some(r#"{"dependencies":[{"id":"missing"}]}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("do not exist"), "{body}");
    for id in &ids {
        let (status, _, body) = request(address, "GET", &format!("/api/tasks/{id}"), None, None);
        assert_eq!(status, 200, "{body}");
        assert!(!body.contains("lastModified"), "{body}");
    }
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn metadata_refresh_matrix_across_routes() {
    fn seed(root: &Path) {
        std::fs::write(
            root.join("backlog")
                .join("tasks")
                .join("task-1 - Alpha.md"),
            "---\nid: TASK-1\ntitle: Alpha\nstatus: To Do\ncreated_date: '2026-01-01T00:00:00Z'\n---\n\nBody\n",
        )
        .expect("seed task");
    }

    // First list read carries lastModified; the refresh read clears it,
    // and a warm detail read stays without it. Missing detail is 404.
    {
        let root = fixture_root();
        seed(&root);
        let address = start_server(state_for(&root)).await;
        let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("lastModified"), "first list read: {body}");
        let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
        assert_eq!(status, 200, "{body}");
        assert!(!body.contains("lastModified"), "refresh list read: {body}");
        let (status, _, body) = request(address, "GET", "/api/tasks/TASK-1", None, None);
        assert_eq!(status, 200, "{body}");
        assert!(!body.contains("lastModified"), "warm detail read: {body}");
        let (status, _, _) = request(address, "GET", "/api/tasks/TASK-99", None, None);
        assert_eq!(status, 404);
        std::fs::remove_dir_all(&root).ok();
    }

    // A cold detail read carries lastModified once; the next one does not.
    {
        let root = fixture_root();
        seed(&root);
        let address = start_server(state_for(&root)).await;
        let (status, _, body) = request(address, "GET", "/api/tasks/TASK-1", None, None);
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("lastModified"), "cold detail read: {body}");
        let (status, _, body) = request(address, "GET", "/api/tasks/TASK-1", None, None);
        assert_eq!(status, 200, "{body}");
        assert!(!body.contains("lastModified"), "warm detail read: {body}");
        std::fs::remove_dir_all(&root).ok();
    }

    // A search including tasks marks the services ready, so the next
    // service read refreshes instead of reporting the cached metadata.
    {
        let root = fixture_root();
        seed(&root);
        let address = start_server(state_for(&root)).await;
        let (status, _, body) = request(address, "GET", "/api/search?query=Alpha", None, None);
        assert_eq!(status, 200, "{body}");
        let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
        assert_eq!(status, 200, "{body}");
        assert!(
            !body.contains("lastModified"),
            "list read after search: {body}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    // A search without tasks retains the cache, so the mutation read
    // still reports the cached lastModified on the update response.
    {
        let root = fixture_root();
        seed(&root);
        let address = start_server(state_for(&root)).await;
        let (status, _, body) = request(
            address,
            "GET",
            "/api/search?query=Alpha&type=document",
            None,
            None,
        );
        assert_eq!(status, 200, "{body}");
        let (status, _, body) = request(
            address,
            "PUT",
            "/api/tasks/TASK-1",
            Some(r#"{"title":"Beta"}"#),
            None,
        );
        assert_eq!(status, 200, "{body}");
        assert!(
            body.contains("lastModified"),
            "update after document search: {body}"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    // A warm search including tasks clears the cache, so the mutation
    // read reports no cached lastModified on the update response.
    {
        let root = fixture_root();
        seed(&root);
        let address = start_server(state_for(&root)).await;
        let (status, _, body) = request(address, "GET", "/api/search?query=Alpha", None, None);
        assert_eq!(status, 200, "{body}");
        let (status, _, body) = request(address, "GET", "/api/search?query=Alpha", None, None);
        assert_eq!(status, 200, "{body}");
        let (status, _, body) = request(
            address,
            "PUT",
            "/api/tasks/TASK-1",
            Some(r#"{"title":"Gamma"}"#),
            None,
        );
        assert_eq!(status, 200, "{body}");
        assert!(
            !body.contains("lastModified"),
            "update after warm task search: {body}"
        );
        std::fs::remove_dir_all(&root).ok();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn move_orders_the_target_column_by_ordinal() {
    let root = fixture_root();
    let tasks = root.join("backlog").join("tasks");
    for (file, id, title, status, ordinal) in [
        ("task-1 - First.md", "TASK-1", "First", "Done", 5000),
        ("task-2 - Second.md", "TASK-2", "Second", "Done", 1000),
        ("task-3 - Third.md", "TASK-3", "Third", "To Do", 3000),
    ] {
        std::fs::write(
            tasks.join(file),
            format!(
                "---\nid: {id}\ntitle: {title}\nstatus: {status}\ncreated_date: '2026-01-01T00:00:00Z'\nordinal: {ordinal}\n---\n\nBody\n"
            ),
        )
        .expect("task file");
    }
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks/move",
        Some(r#"{"taskIds":["task-3"],"targetStatus":"Done"}"#),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let result = serde_json::from_str::<serde_json::Value>(&body).expect("move json");
    let changed = result["changedTasks"].as_array().expect("changed tasks");
    assert_eq!(changed.len(), 1, "{body}");
    assert_eq!(changed[0]["id"], "TASK-3");
    assert_eq!(result["tasks"][0]["ordinal"], 6000, "{body}");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn put_and_create_map_core_fields_and_oracle_errors() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    let (status, _, body) = request(
        address,
        "POST",
        "/api/tasks",
        Some(
            r#"{"title":"Fields","acceptanceCriteriaItems":[{"text":" ac one ","checked":true},{"text":"","checked":true}],"definitionOfDoneAdd":[" dod "]}"#,
        ),
        None,
    );
    assert_eq!(status, 201, "{body}");
    let created = serde_json::from_str::<serde_json::Value>(&body).expect("created json");
    let id = created["id"].as_str().expect("id").to_string();
    let criteria = created["acceptanceCriteriaItems"]
        .as_array()
        .expect("criteria");
    assert_eq!(criteria.len(), 1, "{body}");
    assert_eq!(criteria[0]["text"], "ac one");
    assert_eq!(criteria[0]["checked"], true);
    let dod = created["definitionOfDoneItems"].as_array().expect("dod");
    assert!(dod.iter().any(|item| item["text"] == "dod"), "{body}");

    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some(
            r#"{"acceptanceCriteriaItems":[{"text":"x","checked":true},{"text":"y","checked":false}],"definitionOfDoneAdd":["extra"]}"#,
        ),
        None,
    );
    assert_eq!(status, 200, "{body}");
    let updated = serde_json::from_str::<serde_json::Value>(&body).expect("updated json");
    let criteria = updated["acceptanceCriteriaItems"]
        .as_array()
        .expect("criteria");
    assert_eq!(criteria.len(), 2, "{body}");
    assert_eq!(criteria[0]["checked"], true);
    assert_eq!(criteria[1]["checked"], false);
    let dod = updated["definitionOfDoneItems"].as_array().expect("dod");
    assert!(dod.iter().any(|item| item["text"] == "extra"), "{body}");

    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some(r#"{"definitionOfDoneRemove":[-1]}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("Definition of Done item #-1 not found."),
        "{body}"
    );
    let (status, _, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some(r#"{"definitionOfDoneRemove":["x"]}"#),
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("definitionOfDoneRemove must be an array of finite numbers."),
        "{body}"
    );
    let (status, _, _) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some("[]"),
        None,
    );
    assert_eq!(status, 200);
    let (status, content_type, body) = request(
        address,
        "PUT",
        &format!("/api/tasks/{id}"),
        Some("notjson"),
        None,
    );
    assert_eq!(status, 500, "{body}");
    assert_eq!(content_type, "text/plain;charset=utf-8");
    assert_eq!(body, "Internal Server Error");
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn task_list_and_search_preserve_repeated_parameters_and_validation() {
    let root = fixture_root();
    let state = state_for(&root);
    let address = start_server(state).await;
    for body in [
        r#"{"title":"Alpha","status":"To Do","priority":"High","labels":["one"]}"#,
        r#"{"title":"Beta","status":"Done","priority":"Low","labels":["two"]}"#,
    ] {
        let (status, _, created) = request(address, "POST", "/api/tasks", Some(body), None);
        assert_eq!(status, 201, "{created}");
    }
    let (status, _, body) = request(
        address,
        "GET",
        "/api/tasks?status=To%20Do&status=Done",
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let tasks = serde_json::from_str::<Vec<serde_json::Value>>(&body).expect("tasks json");
    assert_eq!(tasks.len(), 1, "{body}");
    assert_eq!(tasks[0]["title"], "Alpha");
    assert_eq!(tasks[0]["source"], "local");
    let (status, _, body) = request(address, "GET", "/api/tasks?label=one&label=two", None, None);
    assert_eq!(status, 200, "{body}");
    let tasks = serde_json::from_str::<Vec<serde_json::Value>>(&body).expect("tasks json");
    assert_eq!(tasks.len(), 2, "{body}");
    let (_, _, body) = request(address, "GET", "/api/tasks?crossBranch=false", None, None);
    let tasks = serde_json::from_str::<Vec<serde_json::Value>>(&body).expect("tasks json");
    assert!(
        tasks.iter().all(|task| task.get("source").is_none()),
        "{body}"
    );
    let (status, _, body) = request(
        address,
        "GET",
        "/api/tasks?excludeStatus=Done&excludeStatus=To%20Do",
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let tasks = serde_json::from_str::<Vec<serde_json::Value>>(&body).expect("tasks json");
    assert!(tasks.is_empty(), "{body}");
    let (status, _, body) = request(address, "GET", "/api/tasks?priority=Bogus", None, None);
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("Invalid priority filter. Valid values are: High, Medium, Low"),
        "{body}"
    );
    let (status, _, body) = request(address, "GET", "/api/tasks?excludeStatus=Bogus", None, None);
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("Invalid excludeStatus filter: Bogus"),
        "{body}"
    );

    let (status, _, body) = request(
        address,
        "GET",
        "/api/search?type=task&types=document&query=Alpha",
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let (status, _, _) = request(
        address,
        "GET",
        "/api/search?type=bad&type=task&query=Alpha",
        None,
        None,
    );
    assert_eq!(status, 200);
    let (status, _, body) = request(
        address,
        "GET",
        "/api/search?type=bad&types=nope",
        None,
        None,
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("type must be task, document, or decision"),
        "{body}"
    );
    std::fs::remove_dir_all(&root).ok();
}

#[tokio::test(flavor = "multi_thread")]
async fn task_list_and_search_carry_readiness() {
    let root = fixture_root();
    let tasks_dir = root.join("backlog").join("tasks");
    let write = |file: &str, id: &str, title: &str, status: &str, dependencies: &[&str]| {
        let deps = if dependencies.is_empty() {
            "dependencies: []\n".to_string()
        } else {
            let mut text = "dependencies:\n".to_string();
            for dependency in dependencies {
                text.push_str(&format!("  - {dependency}\n"));
            }
            text
        };
        std::fs::write(
            tasks_dir.join(file),
            format!(
                "---\nid: {id}\ntitle: {title}\nstatus: {status}\n{deps}created_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\n---\n\n## Description\n\n{title} body.\n"
            ),
        )
        .expect("task file");
    };
    write("task-1 - Root.md", "TASK-1", "Root Ready", "To Do", &[]);
    write(
        "task-2 - Blocked.md",
        "TASK-2",
        "Blocked Root",
        "To Do",
        &["TASK-1"],
    );
    write("task-3 - Finished.md", "TASK-3", "Finished", "Done", &[]);
    write(
        "task-4 - After Finished.md",
        "TASK-4",
        "After Finished",
        "To Do",
        &["TASK-3"],
    );
    write(
        "task-5 - Advanced.md",
        "TASK-5",
        "Advanced",
        "In Progress",
        &[],
    );
    let state = state_for(&root);
    let address = start_server(state).await;

    let (status, _, body) = request(address, "GET", "/api/tasks", None, None);
    assert_eq!(status, 200, "{body}");
    let tasks = serde_json::from_str::<serde_json::Value>(&body).expect("list json");
    let by_id = |id: &str| {
        tasks
            .as_array()
            .expect("task array")
            .iter()
            .find(|task| task["id"] == id)
            .unwrap_or_else(|| panic!("{id} in list: {body}"))
            .clone()
    };
    for id in ["TASK-1", "TASK-2", "TASK-3", "TASK-4", "TASK-5"] {
        let task = by_id(id);
        assert!(task["isReady"].is_boolean(), "{id} has no isReady: {body}");
        assert!(
            task["readiness"].is_object(),
            "{id} has no readiness: {body}"
        );
        assert_eq!(
            task["readiness"]["isReady"], task["isReady"],
            "{id}: {body}"
        );
    }
    assert_eq!(by_id("TASK-1")["isReady"], serde_json::json!(true));
    assert_eq!(by_id("TASK-1")["isBlocked"], serde_json::json!(false));
    let blocked = by_id("TASK-2");
    assert_eq!(blocked["isReady"], serde_json::json!(false));
    assert_eq!(blocked["isBlocked"], serde_json::json!(true));
    assert_eq!(
        blocked["readiness"]["blockingDependencies"],
        serde_json::json!(["TASK-1"])
    );
    assert_eq!(by_id("TASK-3")["isReady"], serde_json::json!(false));
    assert_eq!(by_id("TASK-3")["isBlocked"], serde_json::json!(false));
    assert_eq!(by_id("TASK-4")["isReady"], serde_json::json!(true));
    assert_eq!(by_id("TASK-5")["isReady"], serde_json::json!(false));
    assert_eq!(by_id("TASK-5")["isBlocked"], serde_json::json!(false));

    // Search carries readiness only when asked.
    let (status, _, body) = request(
        address,
        "GET",
        "/api/search?query=Root&includeReadiness=true",
        None,
        None,
    );
    assert_eq!(status, 200, "{body}");
    let results = serde_json::from_str::<serde_json::Value>(&body).expect("search json");
    let found = results
        .as_array()
        .expect("result array")
        .iter()
        .filter(|entry| entry["type"] == "task")
        .collect::<Vec<_>>();
    assert!(!found.is_empty(), "search found no task: {body}");
    for entry in &found {
        assert!(
            entry["task"]["isReady"].is_boolean(),
            "search task without isReady: {body}"
        );
        assert!(
            entry["task"]["readiness"].is_object(),
            "search task without readiness: {body}"
        );
    }
    let (status, _, body) = request(address, "GET", "/api/search?query=Root", None, None);
    assert_eq!(status, 200, "{body}");
    let results = serde_json::from_str::<serde_json::Value>(&body).expect("search json");
    for entry in results.as_array().expect("result array") {
        if entry["type"] == "task" {
            assert!(
                entry["task"].get("isReady").is_none(),
                "search without the flag gained isReady: {body}"
            );
        }
    }
    std::fs::remove_dir_all(&root).ok();
}
