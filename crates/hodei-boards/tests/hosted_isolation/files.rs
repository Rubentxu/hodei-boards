//! Traversal and symlink tests for project files and the
//! task/evidence stores: escapes outside the authorized
//! scope are denied in the hosted profile, while the local
//! task store link keeps working.

use super::*;

// ---- AC2: traversal / symlink (read and write) ---------------------------

#[cfg(unix)]
#[tokio::test]
async fn ac2_project_file_traversal_and_symlink_reads_stay_inside() {
    let root = copy_fixture("traversal-read");
    let outside = temp_root("outside-read");
    std::fs::write(outside.join("secret.md"), "OUTSIDE-SECRET-MARKER").expect("secret");
    std::os::unix::fs::symlink(outside.join("secret.md"), root.join("link-secret.md"))
        .expect("file symlink");
    std::os::unix::fs::symlink(&outside, root.join("escape")).expect("dir symlink");
    let sink = Arc::new(InMemoryAuditSink::new());
    let app = gated_app(
        &root,
        "acme",
        POLICY,
        HostedLimits::default(),
        Arc::clone(&sink),
    );
    let outside_name = outside.file_name().expect("name").to_string_lossy();
    let absolute = outside.join("secret.md");
    let attacks = vec![
        format!("../{outside_name}/secret.md"),
        absolute.to_string_lossy().to_string(),
        format!("%2e%2e%2f{outside_name}%2fsecret.md"),
        format!("..%5c{outside_name}%5csecret.md"),
        "link-secret.md".to_string(),
        "escape/secret.md".to_string(),
    ];
    for attack in &attacks {
        let uri = format!("/api/project-file?path={attack}");
        let (status, _, body) =
            call(app.clone(), "GET", Some("tok-alice-SECRET"), &uri, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{attack} -> {body}");
        assert!(!body.contains("OUTSIDE-SECRET-MARKER"), "{attack} leaked");
    }
    // Positive control inside the scope still reads.
    let (status, _, _) = call(
        app.clone(),
        "GET",
        Some("tok-alice-SECRET"),
        "/api/project-file?path=backlog/assets/logo.txt",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        sink.records()
            .iter()
            .any(|r| r.outcome == "traversal_denied"),
        "{:?}",
        sink.records()
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

#[cfg(unix)]
#[test]
fn ac2_evidence_store_symlinks_fail_closed_without_writing_outside() {
    use hodei_boards_backlog::evidence::FileEvidenceStore;
    let base = temp_root("evidence-links");
    let backlog = base.join("backlog");
    std::fs::create_dir_all(&backlog).expect("backlog");
    let outside = temp_root("evidence-outside");
    std::fs::write(outside.join("keep.txt"), "keep-me").expect("keep file");
    let record = evidence_record("TASK-1", "ev-hdb33-1");

    // Case A: .evidence itself is a symlink to the outside.
    std::os::unix::fs::symlink(&outside, backlog.join(".evidence")).expect("dir symlink");
    let store = FileEvidenceStore::new(backlog.clone());
    assert!(store.append(record.clone()).is_err());
    assert!(store.load("TASK-1").is_err());
    let mut names: Vec<String> = std::fs::read_dir(&outside)
        .expect("outside")
        .map(|e| e.expect("entry").file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    assert_eq!(
        names,
        vec!["keep.txt".to_string()],
        "nothing written outside"
    );
    assert_eq!(
        std::fs::read_to_string(outside.join("keep.txt")).expect("keep"),
        "keep-me"
    );
    std::fs::remove_file(backlog.join(".evidence")).expect("remove link");

    // Case B: the record file is a planted symlink.
    std::fs::create_dir_all(backlog.join(".evidence")).expect("evidence dir");
    let victim = outside.join("victim.json");
    std::fs::write(&victim, "victim-bytes").expect("victim");
    std::os::unix::fs::symlink(&victim, backlog.join(".evidence/TASK-1.json"))
        .expect("record symlink");
    assert!(store.append(record.clone()).is_err());
    assert!(store.load("TASK-1").is_err());
    assert_eq!(
        std::fs::read_to_string(&victim).expect("victim"),
        "victim-bytes"
    );

    // Case C: confined store works normally (positive control).
    std::fs::remove_file(backlog.join(".evidence/TASK-1.json")).expect("remove link");
    store.append(record).expect("append inside");
    assert_eq!(store.load("TASK-1").expect("load").len(), 1);
    let _ = std::fs::remove_dir_all(&base);
    let _ = std::fs::remove_dir_all(&outside);
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_document_write_with_escaping_docs_dir_denied() {
    let root = copy_fixture("docs-escape");
    let outside_docs = temp_root("outside-docs");
    for name in ["Plain Note.md", "doc-1 - Architecture.md"] {
        std::fs::copy(
            root.join("backlog/docs").join(name),
            outside_docs.join(name),
        )
        .expect("copy doc");
    }
    std::fs::remove_dir_all(root.join("backlog/docs")).expect("remove docs");
    std::os::unix::fs::symlink(&outside_docs, root.join("backlog/docs")).expect("docs symlink");
    let before = std::fs::read_to_string(outside_docs.join("Plain Note.md")).expect("before");
    let sink = Arc::new(InMemoryAuditSink::new());
    let app = gated_app(
        &root,
        "acme",
        POLICY,
        HostedLimits::default(),
        Arc::clone(&sink),
    );
    let (status, _, body) = call(
        app,
        "PUT",
        Some("tok-alice-SECRET"),
        "/api/document-files?path=Plain%20Note.md",
        Some("{\"content\":\"PWNED-OUTSIDE\"}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(
        std::fs::read_to_string(outside_docs.join("Plain Note.md")).expect("after"),
        before,
        "outside document must remain untouched"
    );
    // Second fix wave: the escaping docs directory now refuses
    // at the guard before any handler runs, so the denial is
    // recorded as the guard's traversal_denied instead of the
    // document.write seam.
    assert!(
        sink.records()
            .iter()
            .any(|r| r.outcome == "traversal_denied"),
        "{:?}",
        sink.records()
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside_docs);
}

// ---- HDB-33 fix wave: task-store symlink escape + headerless payload ----

#[cfg(unix)]
#[tokio::test]
async fn ac2_task_store_symlink_outside_denied_read_write_create() {
    let root = copy_fixture("tasks-escape");
    let (outside, outside_file, before) = seed_outside_tasks(&root, "tasks-escape-outside");
    let sink = Arc::new(InMemoryAuditSink::new());
    let app = gated_app(
        &root,
        "acme",
        POLICY,
        HostedLimits::default(),
        Arc::clone(&sink),
    );
    // Read: the outside marker must never come back.
    let (status, _, body) = call(
        app.clone(),
        "GET",
        Some("tok-alice-SECRET"),
        "/api/tasks/TASK-1",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("OUTSIDE-TASK-MARKER-HDB33FIX"), "{body}");
    let (status, _, body) = call(
        app.clone(),
        "GET",
        Some("tok-alice-SECRET"),
        "/api/tasks",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("OUTSIDE-TASK-MARKER-HDB33FIX"), "{body}");
    // Write: a status edit must not rewrite the outside file.
    let (status, _, body) = call(
        app.clone(),
        "PUT",
        Some("tok-alice-SECRET"),
        "/api/tasks/TASK-1",
        Some("{\"status\":\"In Progress\"}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(
        std::fs::read(&outside_file).expect("outside after put"),
        before,
        "outside task must remain byte-identical"
    );
    // Create: no new file may land outside.
    let (status, _, body) = call(
        app.clone(),
        "POST",
        Some("tok-alice-SECRET"),
        "/api/tasks",
        Some("{\"title\":\"Escaped Create\"}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(
        std::fs::read_dir(&outside).expect("outside dir").count(),
        1,
        "no file created outside"
    );
    assert_eq!(std::fs::read(&outside_file).expect("outside bytes"), before);
    assert!(
        sink.records()
            .iter()
            .any(|r| r.outcome == "traversal_denied"),
        "{:?}",
        sink.records()
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_task_file_symlink_outside_denied_read_write() {
    let root = copy_fixture("task-file-escape");
    let outside = temp_root("task-file-outside");
    let mut content =
        std::fs::read_to_string(root.join("backlog/tasks/task-1 - Alpha.md")).expect("fixture");
    content.push_str("\nOUTSIDE-TASK-MARKER-HDB33FIX\n");
    let outside_file = outside.join("victim-task.md");
    std::fs::write(&outside_file, &content).expect("outside task");
    let before = std::fs::read(&outside_file).expect("before");
    let task_file = root.join("backlog/tasks/task-1 - Alpha.md");
    std::fs::remove_file(&task_file).expect("remove task file");
    std::os::unix::fs::symlink(&outside_file, &task_file).expect("task file symlink");
    let sink = Arc::new(InMemoryAuditSink::new());
    let app = gated_app(
        &root,
        "acme",
        POLICY,
        HostedLimits::default(),
        Arc::clone(&sink),
    );
    let (status, _, body) = call(
        app.clone(),
        "GET",
        Some("tok-alice-SECRET"),
        "/api/tasks/TASK-1",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("OUTSIDE-TASK-MARKER-HDB33FIX"), "{body}");
    let (status, _, body) = call(
        app.clone(),
        "GET",
        Some("tok-alice-SECRET"),
        "/api/tasks",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("OUTSIDE-TASK-MARKER-HDB33FIX"), "{body}");
    let (status, _, body) = call(
        app.clone(),
        "PUT",
        Some("tok-alice-SECRET"),
        "/api/tasks/TASK-1",
        Some("{\"status\":\"In Progress\"}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(std::fs::read(&outside_file).expect("after"), before);
    assert!(
        std::fs::symlink_metadata(&task_file)
            .expect("link metadata")
            .file_type()
            .is_symlink(),
        "denied write leaves the planted link untouched"
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_store_family_symlinks_denied_hosted() {
    // drafts/ symlinked outside: listing must not serve the marker.
    {
        let root = copy_fixture("fam-drafts");
        let outside = temp_root("fam-drafts-outside");
        let mut content =
            std::fs::read_to_string(root.join("backlog/drafts/draft-1 - Idea.md")).expect("draft");
        content.push_str("\nOUTSIDE-DRAFT-MARKER-HDB33FIX\n");
        std::fs::write(outside.join("draft-1 - Idea.md"), &content).expect("outside draft");
        std::fs::remove_dir_all(root.join("backlog/drafts")).expect("remove drafts");
        std::os::unix::fs::symlink(&outside, root.join("backlog/drafts")).expect("drafts link");
        let sink = Arc::new(InMemoryAuditSink::new());
        let app = gated_app(
            &root,
            "acme",
            POLICY,
            HostedLimits::default(),
            Arc::clone(&sink),
        );
        let (status, _, body) =
            call(app, "GET", Some("tok-alice-SECRET"), "/api/drafts", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(!body.contains("OUTSIDE-DRAFT-MARKER-HDB33FIX"), "{body}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // archive/tasks symlinked outside: archiving must not move a
    // file outside the scope.
    {
        let root = copy_fixture("fam-archive");
        let outside = temp_root("fam-archive-outside");
        std::fs::remove_dir_all(root.join("backlog/archive/tasks")).expect("remove archive");
        std::os::unix::fs::symlink(&outside, root.join("backlog/archive/tasks"))
            .expect("archive link");
        let sink = Arc::new(InMemoryAuditSink::new());
        let app = gated_app(
            &root,
            "acme",
            POLICY,
            HostedLimits::default(),
            Arc::clone(&sink),
        );
        let (status, _, body) = call(
            app,
            "POST",
            Some("tok-alice-SECRET"),
            "/api/tasks/TASK-1/archive",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(
            std::fs::read_dir(&outside).expect("outside").count(),
            0,
            "nothing archived outside"
        );
        assert!(
            root.join("backlog/tasks/task-1 - Alpha.md").exists(),
            "active task stays inside"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // milestones/ symlinked outside: reads and creates are denied.
    {
        let root = copy_fixture("fam-milestones");
        let outside = temp_root("fam-milestones-outside");
        let mut content = std::fs::read_to_string(root.join("backlog/milestones/m-0 - Release.md"))
            .expect("milestone");
        content.push_str("\nOUTSIDE-MILESTONE-MARKER-HDB33FIX\n");
        let outside_file = outside.join("m-0 - Release.md");
        std::fs::write(&outside_file, &content).expect("outside milestone");
        let before = std::fs::read(&outside_file).expect("before");
        std::fs::remove_dir_all(root.join("backlog/milestones")).expect("remove milestones");
        std::os::unix::fs::symlink(&outside, root.join("backlog/milestones"))
            .expect("milestones link");
        let sink = Arc::new(InMemoryAuditSink::new());
        let app = gated_app(
            &root,
            "acme",
            POLICY,
            HostedLimits::default(),
            Arc::clone(&sink),
        );
        let (status, _, body) = call(
            app.clone(),
            "GET",
            Some("tok-alice-SECRET"),
            "/api/milestones",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(
            !body.contains("OUTSIDE-MILESTONE-MARKER-HDB33FIX"),
            "{body}"
        );
        let (status, _, body) = call(
            app,
            "POST",
            Some("tok-alice-SECRET"),
            "/api/milestones",
            Some("{\"title\":\"Nueva\"}"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(std::fs::read(&outside_file).expect("after"), before);
        assert_eq!(
            std::fs::read_dir(&outside).expect("outside").count(),
            1,
            "no milestone created outside"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // .locks/ (claim store) symlinked outside: the claim route is
    // denied before any lock or record can land outside.
    {
        let root = copy_fixture("fam-claims");
        let outside = temp_root("fam-claims-outside");
        std::os::unix::fs::symlink(&outside, root.join("backlog/.locks")).expect("locks link");
        let sink = Arc::new(InMemoryAuditSink::new());
        let app = gated_app(
            &root,
            "acme",
            POLICY,
            HostedLimits::default(),
            Arc::clone(&sink),
        );
        let (status, _, body) = call(
            app,
            "POST",
            Some("tok-alice-SECRET"),
            "/api/tasks/TASK-1/claim",
            Some("{}"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(
            std::fs::read_dir(&outside).expect("outside").count(),
            0,
            "no claim lock or record outside"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_completed_and_promote_file_symlinks_denied_hosted() {
    // completed/ (legacy archived load directory) symlinked outside:
    // the archived detail must not be served through it.
    {
        let root = copy_fixture("fam-completed");
        let outside = temp_root("fam-completed-outside");
        let mut content =
            std::fs::read_to_string(root.join("backlog/archive/tasks/task-3 - Archived.md"))
                .expect("archived task");
        content.push_str("\nOUTSIDE-COMPLETED-MARKER-HDB33FIX\n");
        std::fs::write(outside.join("task-3 - Archived.md"), &content).expect("outside");
        std::os::unix::fs::symlink(&outside, root.join("backlog/completed"))
            .expect("completed link");
        let policy = format!(
            "{POLICY}\npermit(principal == Iam::User::\"hrn:hodei:iam:global:acme:User/alice\", action == Boards::Action::\"ReadWorkItem\", resource == Boards::WorkItem::\"hrn:hodei:boards:global:acme:WorkItem/TASK-3\");\n"
        );
        let sink = Arc::new(InMemoryAuditSink::new());
        let app = gated_app(
            &root,
            "acme",
            &policy,
            HostedLimits::default(),
            Arc::clone(&sink),
        );
        let (status, _, body) = call(
            app,
            "GET",
            Some("tok-alice-SECRET"),
            "/api/tasks/TASK-3",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(
            !body.contains("OUTSIDE-COMPLETED-MARKER-HDB33FIX"),
            "{body}"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // A single draft file symlinked outside: promotion must not
    // import the outside bytes as a trusted task.
    {
        let root = copy_fixture("fam-promote-file");
        let outside = temp_root("fam-promote-outside");
        let mut content =
            std::fs::read_to_string(root.join("backlog/drafts/draft-1 - Idea.md")).expect("draft");
        content.push_str("\nOUTSIDE-DRAFT-MARKER-HDB33FIX\n");
        let outside_file = outside.join("draft-1 - Idea.md");
        std::fs::write(&outside_file, &content).expect("outside draft");
        let before = std::fs::read(&outside_file).expect("before");
        let draft_file = root.join("backlog/drafts/draft-1 - Idea.md");
        std::fs::remove_file(&draft_file).expect("remove draft file");
        std::os::unix::fs::symlink(&outside_file, &draft_file).expect("draft file link");
        let policy = format!(
            "{POLICY}\npermit(principal == Iam::User::\"hrn:hodei:iam:global:acme:User/alice\", action == Boards::Action::\"WriteWorkItem\", resource == Boards::WorkItem::\"hrn:hodei:boards:global:acme:WorkItem/draft-1\");\npermit(principal == Iam::User::\"hrn:hodei:iam:global:acme:User/alice\", action == Boards::Action::\"WriteWorkItem\", resource == Boards::WorkItem::\"hrn:hodei:boards:global:acme:WorkItem/DRAFT-1\");\n"
        );
        let sink = Arc::new(InMemoryAuditSink::new());
        let app = gated_app(
            &root,
            "acme",
            &policy,
            HostedLimits::default(),
            Arc::clone(&sink),
        );
        let tasks_dir = root.join("backlog/tasks");
        let before_count = std::fs::read_dir(&tasks_dir).expect("tasks").count();
        let (status, _, body) = call(
            app,
            "POST",
            Some("tok-alice-SECRET"),
            "/api/drafts/draft-1/promote",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(
            std::fs::read_dir(&tasks_dir).expect("tasks").count(),
            before_count,
            "no task imported from outside the scope"
        );
        assert_eq!(std::fs::read(&outside_file).expect("after"), before);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_local_task_store_symlink_still_works() {
    // Local compatible profile (no gate): the same symlinked store
    // keeps working exactly as before.
    let root = copy_fixture("local-link-tasks");
    let (outside, outside_file, _before) = seed_outside_tasks(&root, "local-link-outside");
    let project = ProjectContext::open(&root).expect("fixture project");
    let state = LocalApiState::new(project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let app = local_router(state);
    let (status, _, body) = call(app.clone(), "GET", None, "/api/tasks/TASK-1", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("OUTSIDE-TASK-MARKER-HDB33FIX"), "{body}");
    let (status, _, body) = call(
        app.clone(),
        "PUT",
        None,
        "/api/tasks/TASK-1",
        Some("{\"status\":\"In Progress\"}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let after = std::fs::read_to_string(&outside_file).expect("outside after");
    assert!(after.contains("In Progress"), "local edit follows the link");
    let (status, _, body) = call(
        app,
        "POST",
        None,
        "/api/tasks",
        Some("{\"title\":\"Local Outside\"}"),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        std::fs::read_dir(&outside).expect("outside").count(),
        2,
        "local create lands through the link as before"
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}
