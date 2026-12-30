//! Symlink-escape tests for docs, decisions, config and the
//! mutating surfaces (batch, cleanup, duplicates, promote,
//! moves, init, search, workspace records and the git-mode
//! create lock): every escape is denied in the hosted
//! profile, and the traversal guard carries CSP. The local
//! docs/config links keep working.

use super::*;

// ---- HDB-33 second fix wave: docs/decisions dir escape, batch
// file links, put_config, guard CSP, audited surfaces -----------

fn local_app(root: &Path) -> axum::Router {
    let project = ProjectContext::open(root).expect("fixture project");
    local_router(LocalApiState::new(
        project,
        "127.0.0.1",
        IpAddr::from([127, 0, 0, 1]),
    ))
}

/// Replaces one project file with a symlink to an outside copy
/// carrying `marker` appended; returns the outside path and its
/// pre-attack bytes.
#[cfg(unix)]
fn file_link_outside(
    root: &Path,
    rel: &str,
    outside: &Path,
    outside_name: &str,
    marker: &str,
) -> (PathBuf, Vec<u8>) {
    let src = root.join(rel);
    let mut content = std::fs::read_to_string(&src).expect("source file");
    content.push_str(marker);
    let outside_file = outside.join(outside_name);
    std::fs::write(&outside_file, &content).expect("outside file");
    let before = std::fs::read(&outside_file).expect("outside before");
    std::fs::remove_file(&src).expect("remove source file");
    std::os::unix::fs::symlink(&outside_file, &src).expect("plant file link");
    (outside_file, before)
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_docs_decisions_dir_symlink_outside_denied_hosted() {
    // docs/ symlinked outside: detail, list and write all refuse
    // with the uniform 404; the outside sentinel stays identical.
    {
        let root = copy_fixture("docsdir-escape");
        let outside = temp_root("docsdir-escape-outside");
        let mut doc1 = String::new();
        for entry in std::fs::read_dir(root.join("backlog/docs")).expect("docs") {
            let entry = entry.expect("entry");
            if entry.path().is_file() {
                let name = entry.file_name();
                if name == "doc-1 - Architecture.md" {
                    let mut content = std::fs::read_to_string(entry.path()).expect("doc-1");
                    content.push_str("\nOUTSIDE-DOCS-MARKER-HDB33FIX2\n");
                    doc1 = content.clone();
                    std::fs::write(outside.join(&name), content).expect("outside doc");
                } else {
                    std::fs::copy(entry.path(), outside.join(&name)).expect("copy doc");
                }
            }
        }
        let before = std::fs::read(outside.join("doc-1 - Architecture.md")).expect("before");
        assert_eq!(before, doc1.as_bytes());
        std::fs::remove_dir_all(root.join("backlog/docs")).expect("remove docs");
        std::os::unix::fs::symlink(&outside, root.join("backlog/docs")).expect("docs link");
        let sink = Arc::new(InMemoryAuditSink::new());
        let app = gated_app(
            &root,
            "acme",
            POLICY,
            HostedLimits::default(),
            Arc::clone(&sink),
        );
        let (status, headers, body) = call(
            app.clone(),
            "GET",
            Some("tok-alice-SECRET"),
            "/api/docs/doc-1",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(!body.contains("OUTSIDE-DOCS-MARKER-HDB33FIX2"), "{body}");
        assert!(headers.get(header::CONTENT_SECURITY_POLICY).is_some());
        let (status, _, body) = call(
            app.clone(),
            "GET",
            Some("tok-alice-SECRET"),
            "/api/docs",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(!body.contains("OUTSIDE-DOCS-MARKER-HDB33FIX2"), "{body}");
        let (status, _, body) = call(
            app,
            "PUT",
            Some("tok-alice-SECRET"),
            "/api/docs/doc-1",
            Some("{\"content\":\"PWNED-DOC-HDB33FIX2\"}"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(
            std::fs::read(outside.join("doc-1 - Architecture.md")).expect("after"),
            before,
            "outside doc must remain byte-identical"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // decisions/ symlinked outside: detail and list refuse.
    {
        let root = copy_fixture("decdir-escape");
        let outside = temp_root("decdir-escape-outside");
        for entry in std::fs::read_dir(root.join("backlog/decisions")).expect("decisions") {
            let entry = entry.expect("entry");
            if entry.path().is_file() {
                let name = entry.file_name();
                if name == "decision-1 - Adopt Fuse.md" {
                    let mut content = std::fs::read_to_string(entry.path()).expect("decision-1");
                    content.push_str("\nOUTSIDE-DECISION-MARKER-HDB33FIX2\n");
                    std::fs::write(outside.join(&name), content).expect("outside decision");
                } else {
                    std::fs::copy(entry.path(), outside.join(&name)).expect("copy decision");
                }
            }
        }
        std::fs::remove_dir_all(root.join("backlog/decisions")).expect("remove decisions");
        std::os::unix::fs::symlink(&outside, root.join("backlog/decisions"))
            .expect("decisions link");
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
            "/api/decisions/decision-1",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(
            !body.contains("OUTSIDE-DECISION-MARKER-HDB33FIX2"),
            "{body}"
        );
        let (status, _, body) =
            call(app, "GET", Some("tok-alice-SECRET"), "/api/decisions", None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(
            !body.contains("OUTSIDE-DECISION-MARKER-HDB33FIX2"),
            "{body}"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // Positive control: docs/decisions inside the project serve.
    {
        let root = copy_fixture("docsdir-inside");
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
            "/api/docs/doc-1",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("Architecture"), "{body}");
        let (status, _, body) = call(
            app,
            "GET",
            Some("tok-alice-SECRET"),
            "/api/decisions/decision-1",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("Fuse"), "{body}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_local_docs_config_symlink_still_works() {
    // Local profile (no gate): the same linked docs store reads
    // and the linked config file writes exactly as before.
    {
        let root = copy_fixture("local-docsdir");
        let outside = temp_root("local-docsdir-outside");
        for entry in std::fs::read_dir(root.join("backlog/docs")).expect("docs") {
            let entry = entry.expect("entry");
            if entry.path().is_file() {
                let name = entry.file_name();
                if name == "doc-1 - Architecture.md" {
                    let mut content = std::fs::read_to_string(entry.path()).expect("doc-1");
                    content.push_str("\nLOCAL-DOCS-MARKER-HDB33FIX2\n");
                    std::fs::write(outside.join(&name), content).expect("outside doc");
                } else {
                    std::fs::copy(entry.path(), outside.join(&name)).expect("copy doc");
                }
            }
        }
        std::fs::remove_dir_all(root.join("backlog/docs")).expect("remove docs");
        std::os::unix::fs::symlink(&outside, root.join("backlog/docs")).expect("docs link");
        let app = local_app(&root);
        let (status, _, body) = call(app, "GET", None, "/api/docs/doc-1", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("LOCAL-DOCS-MARKER-HDB33FIX2"), "{body}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    {
        let root = copy_fixture("local-configlink");
        let outside = temp_root("local-configlink-outside");
        let (outside_file, _) = file_link_outside(
            &root,
            "backlog/config.yml",
            &outside,
            "cfg.yml",
            "\n# local\n",
        );
        let app = local_app(&root);
        let (status, _, body) = call(
            app,
            "PUT",
            None,
            "/api/config",
            Some("{\"projectName\":\"LocalCfgHDB33\"}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let after = std::fs::read_to_string(&outside_file).expect("outside config");
        assert!(after.contains("LocalCfgHDB33"), "{after}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_batch_move_reorder_file_symlink_outside_denied_hosted() {
    // move: TASK-1 file is a planted symlink; alice holds
    // WriteWorkItem+TASK-1 and WriteSource, but the batch
    // partition treats the non-confined file as not writable:
    // nothing mutates, nothing names TASK-1 back.
    {
        let root = copy_fixture("batch-move");
        let outside = temp_root("batch-move-outside");
        let (outside_file, before) = file_link_outside(
            &root,
            "backlog/tasks/task-1 - Alpha.md",
            &outside,
            "victim.md",
            "\nBATCH-MOVE-MARKER-HDB33FIX2\n",
        );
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
            "/api/tasks/move",
            Some("{\"taskIds\":[\"TASK-1\"],\"targetStatus\":\"Done\"}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            std::fs::read(&outside_file).expect("outside after move"),
            before,
            "move must not rewrite the outside file"
        );
        assert!(!body.contains("TASK-1"), "withheld id named back: {body}");
        assert!(!body.contains("BATCH-MOVE-MARKER-HDB33FIX2"), "{body}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // reorder: same planted file as primary task.
    {
        let root = copy_fixture("batch-reorder");
        let outside = temp_root("batch-reorder-outside");
        let (outside_file, before) = file_link_outside(
            &root,
            "backlog/tasks/task-1 - Alpha.md",
            &outside,
            "victim.md",
            "\nBATCH-REORDER-MARKER-HDB33FIX2\n",
        );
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
            "/api/tasks/reorder",
            Some(
                "{\"taskId\":\"TASK-1\",\"targetStatus\":\"In Progress\",\
                 \"orderedTaskIds\":[\"TASK-1\",\"TASK-2\"]}",
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            std::fs::read(&outside_file).expect("outside after reorder"),
            before,
            "reorder must not rewrite the outside file"
        );
        assert!(!body.contains("TASK-1"), "withheld id named back: {body}");
        assert!(!body.contains("BATCH-REORDER-MARKER-HDB33FIX2"), "{body}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_put_config_symlink_outside_denied_hosted() {
    // config.yml symlinked outside: PUT /api/config must refuse
    // before save_config and leave the sentinel byte-identical.
    {
        let root = copy_fixture("config-escape");
        let outside = temp_root("config-escape-outside");
        let (outside_file, before) = file_link_outside(
            &root,
            "backlog/config.yml",
            &outside,
            "cfg.yml",
            "\n# CONFIG-MARKER-HDB33FIX2\n",
        );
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
            "/api/config",
            Some("{\"projectName\":\"PWNED-CFG-HDB33FIX2\"}"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(!body.contains("PWNED-CFG-HDB33FIX2"), "{body}");
        assert_eq!(
            std::fs::read(&outside_file).expect("outside config after"),
            before,
            "put_config must not rewrite the outside file"
        );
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
    // Positive control: a regular in-project config writes.
    {
        let root = copy_fixture("config-inside");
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
            "/api/config",
            Some("{\"projectName\":\"InsideCfgHDB33\"}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let saved = std::fs::read_to_string(root.join("backlog/config.yml")).expect("config");
        assert!(saved.contains("InsideCfgHDB33"), "{saved}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_traversal_guard_rejection_carries_csp() {
    // P3: the guard's uniform traversal 404 must carry the
    // hosted hardening headers like every other rejection.
    let root = copy_fixture("guard-csp");
    let (outside, _outside_file, _before) = seed_outside_tasks(&root, "guard-csp-outside");
    let sink = Arc::new(InMemoryAuditSink::new());
    let app = gated_app(
        &root,
        "acme",
        POLICY,
        HostedLimits::default(),
        Arc::clone(&sink),
    );
    let (status, headers, body) = call(
        app,
        "GET",
        Some("tok-alice-SECRET"),
        "/api/tasks/TASK-1",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let csp = headers
        .get(header::CONTENT_SECURITY_POLICY)
        .expect("traversal 404 must carry CSP")
        .to_str()
        .expect("csp value");
    assert!(csp.contains("default-src"), "{csp}");
    assert_eq!(
        headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|value| value.to_str().ok()),
        Some("nosniff")
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_cleanup_execute_file_symlink_outside_denied_hosted() {
    // Audited surface: cleanup/execute partitions by write
    // authorization through the same seam as move/reorder. A
    // terminal TASK-1 whose file is a planted symlink must not
    // be archived through the link.
    let root = copy_fixture("cleanup-link");
    let outside = temp_root("cleanup-link-outside");
    let src = root.join("backlog/tasks/task-1 - Alpha.md");
    let mut content = std::fs::read_to_string(&src).expect("task-1");
    content = content.replace("status: To Do", "status: Done");
    content.push_str("\nCLEANUP-MARKER-HDB33FIX2\n");
    let outside_file = outside.join("victim.md");
    std::fs::write(&outside_file, &content).expect("outside task");
    let before = std::fs::read(&outside_file).expect("before");
    std::fs::remove_file(&src).expect("remove task file");
    std::os::unix::fs::symlink(&outside_file, &src).expect("plant link");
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
        "/api/tasks/cleanup/execute",
        Some("{\"taskIds\":[\"TASK-1\"]}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        std::fs::read(&outside_file).expect("outside after cleanup"),
        before,
        "cleanup must not archive through the planted link"
    );
    assert!(
        std::fs::symlink_metadata(&src)
            .expect("link metadata")
            .file_type()
            .is_symlink(),
        "planted link stays in place"
    );
    assert!(body.contains("archived 0 of 1"), "{body}");
    assert!(!body.contains("CLEANUP-MARKER-HDB33FIX2"), "{body}");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_duplicates_repair_file_symlink_outside_denied_hosted() {
    // Audited surface: duplicate repair partitions changes by
    // owner write access; the same per-file confinement rule
    // excludes a symlinked duplicate from the applied plan.
    let root = copy_fixture("dup-link");
    let outside = temp_root("dup-link-outside");
    let (outside_file, before) = file_link_outside(
        &root,
        "backlog/tasks/task-1 - Alpha.md",
        &outside,
        "victim.md",
        "\nDUP-MARKER-HDB33FIX2\n",
    );
    // Restore the real TASK-1 (genuine bytes without the marker)
    // and plant the duplicate as the symlinked second copy,
    // which sorts after the real file in the repair plan.
    let alpha = root.join("backlog/tasks/task-1 - Alpha.md");
    std::fs::remove_file(&alpha).expect("remove link");
    let mut genuine = String::from_utf8(before.clone()).expect("utf8");
    genuine = genuine.replace("\nDUP-MARKER-HDB33FIX2\n", "");
    std::fs::write(&alpha, genuine).expect("restore real task-1");
    let zebra = root.join("backlog/tasks/task-1 - Zebra.md");
    std::os::unix::fs::symlink(&outside_file, &zebra).expect("plant duplicate link");
    let tasks_before = std::fs::read_dir(root.join("backlog/tasks"))
        .expect("tasks")
        .count();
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
        "/api/tasks/duplicates",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let preview: serde_json::Value = serde_json::from_str(&body).expect("preview json");
    let fingerprint = preview["fingerprint"]
        .as_str()
        .expect("preview fingerprint")
        .to_string();
    let (status, _, body) = call(
        app,
        "POST",
        Some("tok-alice-SECRET"),
        "/api/tasks/duplicates",
        Some(&format!("{{\"fingerprint\":\"{fingerprint}\"}}")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        std::fs::read(&outside_file).expect("outside after repair"),
        before,
        "repair must not rename or rewrite through the planted link"
    );
    assert_eq!(
        std::fs::read_dir(root.join("backlog/tasks"))
            .expect("tasks after")
            .count(),
        tasks_before,
        "no duplicate file created or removed by the repair"
    );
    assert!(!body.contains("DUP-MARKER-HDB33FIX2"), "{body}");
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_promote_answer_file_symlink_outside_denied_hosted() {
    // Audited surface: promote-answer rewrites the source task
    // (question link) and creates a decision. A symlinked source
    // file refuses the whole promotion before the core runs.
    let question_block = "\n## Questions & answers\n\n\
        <!-- SECTION:QUESTIONS:BEGIN -->\n\
        ### Q1\n\nAsked 2026-01-01T00:00:00Z by @agent\n\n\
        > Which timezone?\n\nAnswered 2026-01-01T00:00:00Z by @alex\n\n\
        > Use UTC.\n<!-- SECTION:QUESTIONS:END -->\n";
    {
        let root = copy_fixture("promote-link");
        let outside = temp_root("promote-link-outside");
        let src = root.join("backlog/tasks/task-1 - Alpha.md");
        let mut content = std::fs::read_to_string(&src).expect("task-1");
        content.push_str(question_block);
        content.push_str("PROMOTE-MARKER-HDB33FIX2\n");
        let outside_file = outside.join("victim.md");
        std::fs::write(&outside_file, &content).expect("outside task");
        let before = std::fs::read(&outside_file).expect("before");
        std::fs::remove_file(&src).expect("remove task file");
        std::os::unix::fs::symlink(&outside_file, &src).expect("plant link");
        let decisions_before = std::fs::read_dir(root.join("backlog/decisions"))
            .expect("decisions")
            .count();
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
            "/api/tasks/TASK-1/promote-answer",
            Some("{\"index\":1,\"title\":\"Promoted Rule HDB33\"}"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(!body.contains("PROMOTE-MARKER-HDB33FIX2"), "{body}");
        assert_eq!(
            std::fs::read(&outside_file).expect("outside after promote"),
            before,
            "promote-answer must not rewrite the outside task"
        );
        assert_eq!(
            std::fs::read_dir(root.join("backlog/decisions"))
                .expect("decisions after")
                .count(),
            decisions_before,
            "no decision created from the planted link"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // Positive control: a real in-project answered question promotes.
    {
        let root = copy_fixture("promote-inside");
        let src = root.join("backlog/tasks/task-1 - Alpha.md");
        let mut content = std::fs::read_to_string(&src).expect("task-1");
        content.push_str(question_block);
        std::fs::write(&src, content).expect("rewrite task with question");
        let decisions_before = std::fs::read_dir(root.join("backlog/decisions"))
            .expect("decisions")
            .count();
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
            "/api/tasks/TASK-1/promote-answer",
            Some("{\"index\":1,\"title\":\"Promoted Rule HDB33\"}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            std::fs::read_dir(root.join("backlog/decisions"))
                .expect("decisions after")
                .count(),
            decisions_before + 1,
            "exactly one decision promoted inside the project"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[tokio::test]
async fn ac2_unauthorized_answer_and_promote_create_no_records_s06() {
    use hodei_boards_backlog::decisions::DecisionStore;
    use hodei_boards_backlog::project::ProjectContext;
    use hodei_boards_backlog::promotion::{promote_answer, PromoteAnswerEdits};
    use hodei_boards_backlog::questions::needs_feedback;
    use hodei_boards_backlog::task::load_all_tasks;

    let open_question_block = "\n## Questions & answers\n\n\
        <!-- SECTION:QUESTIONS:BEGIN -->\n\
        ### Q1\n\nAsked 2026-01-01T00:00:00Z by @agent\n\n\
        > Which timezone?\n<!-- SECTION:QUESTIONS:END -->\n";
    let root = copy_fixture("s06-authz");
    let src = root.join("backlog/tasks/task-1 - Alpha.md");
    let mut content = std::fs::read_to_string(&src).expect("task-1");
    content.push_str(open_question_block);
    std::fs::write(&src, content).expect("rewrite task with open question");

    let sink = Arc::new(InMemoryAuditSink::new());
    let app = gated_app(
        &root,
        "acme",
        POLICY,
        HostedLimits::default(),
        Arc::clone(&sink),
    );
    let decisions_before = std::fs::read_dir(root.join("backlog/decisions"))
        .expect("decisions")
        .count();

    // Unauthenticated and read-only actors cannot answer Q1 or promote answers.
    for token in [None, Some("tok-bob-SECRET")] {
        let (status, _, body) = call(
            app.clone(),
            "PUT",
            token,
            "/api/tasks/TASK-1",
            Some("{\"answerQuestion\":{\"index\":1,\"body\":\"Unauthorized answer\"}}"),
        )
        .await;
        assert!(
            matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
            "expected auth refusal for answer, got {status}: {body}"
        );
        let (status, _, body) = call(
            app.clone(),
            "POST",
            token,
            "/api/tasks/TASK-1/promote-answer",
            Some("{\"index\":1,\"title\":\"Unauthorized decision\"}"),
        )
        .await;
        assert!(
            matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
            "expected auth refusal for promote, got {status}: {body}"
        );
    }

    let project = ProjectContext::open(&root).expect("open project");
    let tasks = load_all_tasks(&project).expect("load tasks");
    let t1 = tasks.iter().find(|t| t.id == "TASK-1").expect("TASK-1");
    assert!(needs_feedback(t1));
    assert!(t1.questions[0].answer.is_none());
    assert_eq!(
        std::fs::read_dir(root.join("backlog/decisions"))
            .expect("decisions after auth refusals")
            .count(),
        decisions_before
    );

    // Authorized actor answers Q1 (last open question clears needsFeedback).
    let (status, _, body) = call(
        app.clone(),
        "PUT",
        Some("tok-alice-SECRET"),
        "/api/tasks/TASK-1",
        Some("{\"answerQuestion\":{\"index\":1,\"body\":\"Use UTC.\",\"author\":\"@alice\"}}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let tasks = load_all_tasks(&project).expect("reload tasks after answer");
    let t1 = tasks.iter().find(|t| t.id == "TASK-1").expect("TASK-1");
    assert!(!needs_feedback(t1));

    // Read-only actor still cannot promote the answered question.
    let (status, _, body) = call(
        app.clone(),
        "POST",
        Some("tok-bob-SECRET"),
        "/api/tasks/TASK-1/promote-answer",
        Some("{\"index\":1,\"title\":\"Bob must not promote\"}"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(
        std::fs::read_dir(root.join("backlog/decisions"))
            .expect("decisions after bob promote")
            .count(),
        decisions_before
    );

    // Authorized GUI promotion creates decision-1; repeating via agent API keeps the same record.
    let (status, _, body) = call(
        app,
        "POST",
        Some("tok-alice-SECRET"),
        "/api/tasks/TASK-1/promote-answer",
        Some("{\"index\":1,\"title\":\"Use UTC for exports\"}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let gui_json: serde_json::Value = serde_json::from_str(&body).expect("gui promote json");
    let gui_id = gui_json["id"].as_str().expect("decision id");

    let agent_repeat = promote_answer(
        &project,
        "TASK-1",
        1,
        PromoteAnswerEdits {
            title: Some("Agent retry must not duplicate".to_string()),
            decision: None,
        },
    )
    .expect("agent repeat promote");
    assert_eq!(agent_repeat.id, gui_id);
    assert_eq!(agent_repeat.title, "Use UTC for exports");

    let store = DecisionStore::from_project(&project);
    let reopened_decision = store
        .get_decision(gui_id)
        .expect("get decision")
        .expect("decision exists");
    let reopened_tasks = load_all_tasks(&project).expect("reopen tasks");
    let reopened_task = reopened_tasks
        .iter()
        .find(|t| t.id == "TASK-1")
        .expect("TASK-1");
    assert_eq!(
        reopened_task.questions[0].decision_id.as_deref(),
        Some(gui_id)
    );
    let all_decisions = store.list_decisions().expect("list decisions");
    assert_eq!(
        hodei_boards_backlog::decisions::validated_question_decision_links(
            &reopened_task.id,
            &reopened_task.questions,
            &all_decisions,
        )
        .get(&1)
        .map(String::as_str),
        Some(gui_id)
    );
    assert_eq!(
        reopened_decision
            .source_question
            .as_ref()
            .map(|s| (s.task_id.as_str(), s.index)),
        Some(("TASK-1", 1))
    );
    assert_eq!(
        reopened_task.questions[0].promotion_id,
        reopened_decision.promotion_id
    );
    assert_eq!(
        std::fs::read_dir(root.join("backlog/decisions"))
            .expect("decisions after repeat")
            .count(),
        decisions_before + 1
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_move_decision_to_workspace_dest_escape_denied_hosted() {
    use hodei_boards::interfaces::local_api::workspace_router;
    use hodei_boards::interfaces::local_api::WorkspaceApiState;
    use hodei_boards_backlog::config::BacklogConfig;
    use hodei_boards_backlog::project::ConfigLocation;
    use hodei_boards_backlog::workspace::WorkspaceProject;
    use std::collections::HashMap;

    fn build_app(
        alpha_root: &Path,
        ws_root: &Path,
        manifest: &Path,
        sink: Arc<InMemoryAuditSink>,
    ) -> axum::Router {
        let policy = format!(
            "{POLICY}\npermit(principal == Iam::User::\"hrn:hodei:iam:global:acme:User/alice\", action == Boards::Action::\"WriteDecision\", resource == Boards::Decision::\"hrn:hodei:boards:global:acme:Decision/decision-1\");\n"
        );
        let gate = gated_gate("acme", &policy, "rev-wsmove", HostedLimits::default(), sink);
        let alpha_project = ProjectContext::open(alpha_root).expect("alpha project");
        let mut alpha_state =
            LocalApiState::new(alpha_project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
                .with_hosted_gate(gate);
        alpha_state.mark_workspace_project("alpha".to_string(), manifest.to_path_buf());
        let records_context = ProjectContext {
            root: ws_root.to_path_buf(),
            backlog_dir_name: "backlog".to_string(),
            backlog_path: ws_root.join("backlog"),
            config_path: manifest.to_path_buf(),
            config_source: ConfigLocation::Folder,
            config: BacklogConfig::default(),
            config_written: false,
            checkout: None,
        };
        let records_state =
            LocalApiState::new(records_context, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
        let mut states: HashMap<String, LocalApiState> = HashMap::new();
        states.insert("alpha".to_string(), alpha_state);
        let ws_state = WorkspaceApiState::new(
            manifest.to_path_buf(),
            "backlog".to_string(),
            vec![WorkspaceProject {
                id: "alpha".to_string(),
                path: alpha_root.to_path_buf(),
                name: None,
                error: None,
            }],
            states,
            records_state,
            "127.0.0.1",
            IpAddr::from([127, 0, 0, 1]),
        );
        workspace_router(ws_state)
    }

    // Escape: the workspace records decisions directory is a
    // symlink to an outside folder; the move must refuse before
    // publishing there and keep the source decision in alpha.
    {
        let alpha_root = copy_fixture("wsmove-alpha");
        let ws_root = temp_root("wsmove-ws");
        let outside = temp_root("wsmove-outside");
        let manifest = ws_root.join("backlog-workspace.yml");
        std::fs::write(
            &manifest,
            format!("projects:\n  alpha: {{path: {}}}\n", alpha_root.display()),
        )
        .expect("manifest");
        std::fs::create_dir_all(ws_root.join("backlog")).expect("records backlog");
        std::os::unix::fs::symlink(&outside, ws_root.join("backlog/decisions"))
            .expect("dest decisions link");
        let sink = Arc::new(InMemoryAuditSink::new());
        let app = build_app(&alpha_root, &ws_root, &manifest, Arc::clone(&sink));
        let (status, _, body) = call(
            app,
            "POST",
            Some("tok-alice-SECRET"),
            "/projects/alpha/api/decisions/decision-1/move-to-workspace",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(
            std::fs::read_dir(&outside).expect("outside dest").count(),
            0,
            "nothing published outside the workspace root"
        );
        assert!(
            alpha_root
                .join("backlog/decisions/decision-1 - Adopt Fuse.md")
                .exists(),
            "source decision stays in the project"
        );
        let _ = std::fs::remove_dir_all(&alpha_root);
        let _ = std::fs::remove_dir_all(&ws_root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // Positive control: a confined destination receives the move.
    {
        let alpha_root = copy_fixture("wsmove-alpha-ok");
        let ws_root = temp_root("wsmove-ws-ok");
        let manifest = ws_root.join("backlog-workspace.yml");
        std::fs::write(
            &manifest,
            format!("projects:\n  alpha: {{path: {}}}\n", alpha_root.display()),
        )
        .expect("manifest");
        std::fs::create_dir_all(ws_root.join("backlog/decisions")).expect("records decisions");
        let sink = Arc::new(InMemoryAuditSink::new());
        let app = build_app(&alpha_root, &ws_root, &manifest, Arc::clone(&sink));
        let (status, _, body) = call(
            app,
            "POST",
            Some("tok-alice-SECRET"),
            "/projects/alpha/api/decisions/decision-1/move-to-workspace",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            ws_root
                .join("backlog/decisions/decision-1 - Adopt-Fuse.md")
                .exists()
                || std::fs::read_dir(ws_root.join("backlog/decisions"))
                    .expect("dest decisions")
                    .count()
                    == 1,
            "decision published inside the workspace records store"
        );
        assert!(
            !alpha_root
                .join("backlog/decisions/decision-1 - Adopt Fuse.md")
                .exists(),
            "source copy removed after a confined move"
        );
        let _ = std::fs::remove_dir_all(&alpha_root);
        let _ = std::fs::remove_dir_all(&ws_root);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_init_project_dest_escape_denied_hosted() {
    // Audited surface: POST /api/init is a served gated route.
    // A pre-planted `backlog/` symlink to an outside folder must
    // refuse the init and create nothing outside.
    {
        let root = temp_root("init-escape");
        let outside = temp_root("init-escape-outside");
        std::os::unix::fs::symlink(&outside, root.join("backlog")).expect("backlog link");
        let sink = Arc::new(InMemoryAuditSink::new());
        let gate = gated_gate(
            "acme",
            POLICY,
            "rev-init",
            HostedLimits::default(),
            Arc::clone(&sink),
        );
        let state =
            LocalApiState::uninitialized(root.clone(), "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
                .with_hosted_gate(gate);
        let app = local_router(state);
        let (status, _, body) = call(
            app,
            "POST",
            Some("tok-alice-SECRET"),
            "/api/init",
            Some("{\"projectName\":\"PwnInit\",\"filesystemOnly\":true}"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(
            std::fs::read_dir(&outside).expect("outside").count(),
            0,
            "init created nothing outside the served root"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // Positive control: init inside a clean root still works.
    {
        let root = temp_root("init-inside");
        let sink = Arc::new(InMemoryAuditSink::new());
        let gate = gated_gate(
            "acme",
            POLICY,
            "rev-init-ok",
            HostedLimits::default(),
            Arc::clone(&sink),
        );
        let state =
            LocalApiState::uninitialized(root.clone(), "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
                .with_hosted_gate(gate);
        let app = local_router(state);
        let (status, _, body) = call(
            app,
            "POST",
            Some("tok-alice-SECRET"),
            "/api/init",
            Some("{\"projectName\":\"FreshInit\",\"filesystemOnly\":true}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("\"success\":true"), "{body}");
        assert!(root.join("backlog/config.yml").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_search_and_subdir_symlink_reads_denied_hosted() {
    // Third fix wave P1-A: search shared the authz-only visible
    // filter, so a symlinked document/decision file surfaced its
    // raw content there after list/detail already refused it; a
    // symlinked docs subdirectory surfaced in list and search.
    {
        let root = copy_fixture("fix3-search-docfile");
        let outside = temp_root("fix3-search-docfile-outside");
        let _ = file_link_outside(
            &root,
            "backlog/docs/doc-1 - Architecture.md",
            &outside,
            "doc.md",
            "\nFIX3DOCFILEMARKER\n",
        );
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
            "/api/search?query=FIX3DOCFILEMARKER&type=document",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("FIX3DOCFILEMARKER"), "{body}");
        let (status, _, body) = call(app, "GET", Some("tok-alice-SECRET"), "/api/docs", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("FIX3DOCFILEMARKER"), "{body}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    {
        let root = copy_fixture("fix3-search-decfile");
        let outside = temp_root("fix3-search-decfile-outside");
        let _ = file_link_outside(
            &root,
            "backlog/decisions/decision-1 - Adopt Fuse.md",
            &outside,
            "dec.md",
            "\nFIX3DECISIONFILEMARKER\n",
        );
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
            "GET",
            Some("tok-alice-SECRET"),
            "/api/search?query=FIX3DECISIONFILEMARKER&type=decision",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("FIX3DECISIONFILEMARKER"), "{body}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    {
        let root = copy_fixture("fix3-docsubdir");
        let outside = temp_root("fix3-docsubdir-outside");
        let mut content =
            std::fs::read_to_string(root.join("backlog/docs/doc-1 - Architecture.md"))
                .expect("doc-1");
        content = content.replace("title: Architecture", "title: FIX3SUBDIRTITLE");
        content.push_str("\nFIX3SUBDIRBODYMARKER\n");
        std::fs::write(outside.join("doc-1 - Architecture.md"), &content).expect("outside doc");
        std::fs::remove_file(root.join("backlog/docs/doc-1 - Architecture.md"))
            .expect("remove doc-1");
        std::os::unix::fs::symlink(&outside, root.join("backlog/docs/link")).expect("subdir link");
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
            "/api/docs",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("FIX3SUBDIRTITLE"), "{body}");
        let (status, _, body) = call(
            app,
            "GET",
            Some("tok-alice-SECRET"),
            "/api/search?query=FIX3SUBDIRBODYMARKER&type=document",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(!body.contains("FIX3SUBDIRBODYMARKER"), "{body}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // Positive control: a clean search still finds the document.
    {
        let root = copy_fixture("fix3-search-inside");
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
            "GET",
            Some("tok-alice-SECRET"),
            "/api/search?query=Architecture&type=document",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("Architecture"), "{body}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_document_destination_symlink_outside_denied_hosted() {
    // Third fix wave P1-B: create, move-on-update and archive
    // destinations under docs/ were confined only at docs/
    // itself, so a symlinked subdirectory carried the final
    // write outside the root.
    {
        let root = copy_fixture("fix3-docdest-create-ok");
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
            "/api/docs",
            Some("{\"title\":\"Fix3CtrlDoc\",\"path\":\"newsub\",\"content\":\"hi\"}"),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(
            std::fs::read_dir(root.join("backlog/docs/newsub"))
                .expect("newsub")
                .count(),
            1
        );
        let _ = std::fs::remove_dir_all(&root);
    }
    {
        let root = copy_fixture("fix3-docdest-create");
        let outside = temp_root("fix3-docdest-create-outside");
        std::os::unix::fs::symlink(&outside, root.join("backlog/docs/link"))
            .expect("create dest link");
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
            "/api/docs",
            Some("{\"title\":\"Fix3PwnDoc\",\"path\":\"link\",\"content\":\"FIX3PWN\"}"),
        )
        .await;
        assert_ne!(status, StatusCode::CREATED, "{body}");
        assert_eq!(
            std::fs::read_dir(&outside).expect("outside").count(),
            0,
            "create wrote outside via subdir symlink: {body}"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    {
        let root = copy_fixture("fix3-docdest-put");
        let outside = temp_root("fix3-docdest-put-outside");
        std::os::unix::fs::symlink(&outside, root.join("backlog/docs/link"))
            .expect("put dest link");
        let sink = Arc::new(InMemoryAuditSink::new());
        let app = gated_app(
            &root,
            "acme",
            POLICY,
            HostedLimits::default(),
            Arc::clone(&sink),
        );
        let origin = root.join("backlog/docs/doc-1 - Architecture.md");
        let (status, _, body) = call(
            app,
            "PUT",
            Some("tok-alice-SECRET"),
            "/api/docs/doc-1",
            Some("{\"path\":\"link\"}"),
        )
        .await;
        assert_ne!(status, StatusCode::OK, "{body}");
        assert_eq!(
            std::fs::read_dir(&outside).expect("outside").count(),
            0,
            "update moved outside via new path: {body}"
        );
        assert!(origin.exists(), "origin document displaced: {body}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    {
        let root = copy_fixture("fix3-docdest-archive");
        let outside = temp_root("fix3-docdest-archive-outside");
        let guides = root.join("backlog/docs/guides");
        std::fs::create_dir_all(&guides).expect("guides");
        std::fs::rename(
            root.join("backlog/docs/doc-1 - Architecture.md"),
            guides.join("doc-1 - Architecture.md"),
        )
        .expect("stage doc in guides");
        std::fs::create_dir_all(root.join("backlog/archive/docs")).expect("archive docs");
        std::os::unix::fs::symlink(&outside, root.join("backlog/archive/docs/guides"))
            .expect("archive dest link");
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
            "/api/docs/doc-1/archive",
            None,
        )
        .await;
        assert_ne!(status, StatusCode::OK, "{body}");
        assert_eq!(
            std::fs::read_dir(&outside).expect("outside").count(),
            0,
            "archive moved outside via archive subdir symlink: {body}"
        );
        assert!(
            guides.join("doc-1 - Architecture.md").exists(),
            "source document displaced: {body}"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_workspace_record_index_symlink_denied_hosted() {
    use hodei_boards::interfaces::local_api::workspace_router;
    use hodei_boards::interfaces::local_api::WorkspaceApiState;
    use hodei_boards_backlog::config::BacklogConfig;
    use hodei_boards_backlog::project::ConfigLocation;
    use hodei_boards_backlog::workspace::WorkspaceProject;
    use std::collections::HashMap;

    // Third fix wave P1-A: the workspace record index returned
    // raw content for records whose files are planted symlinks.
    let alpha_root = copy_fixture("fix3-recidx-alpha");
    let ws_root = temp_root("fix3-recidx-ws");
    let outside = temp_root("fix3-recidx-outside");
    let manifest = ws_root.join("backlog-workspace.yml");
    std::fs::write(
        &manifest,
        format!("projects:\n  alpha: {{path: {}}}\n", alpha_root.display()),
    )
    .expect("manifest");
    std::fs::create_dir_all(ws_root.join("backlog/docs")).expect("records docs");
    std::fs::create_dir_all(ws_root.join("backlog/decisions")).expect("records decisions");
    let mut doc_content =
        std::fs::read_to_string(alpha_root.join("backlog/docs/doc-1 - Architecture.md"))
            .expect("alpha doc");
    doc_content.push_str("\nFIX3RECIDXDOCMARKER\n");
    let doc_outside = outside.join("doc.md");
    std::fs::write(&doc_outside, &doc_content).expect("outside doc");
    std::os::unix::fs::symlink(
        &doc_outside,
        ws_root.join("backlog/docs/doc-1 - Architecture.md"),
    )
    .expect("records doc link");
    let mut dec_content =
        std::fs::read_to_string(alpha_root.join("backlog/decisions/decision-1 - Adopt Fuse.md"))
            .expect("alpha decision");
    dec_content.push_str("\nFIX3RECIDXDECMARKER\n");
    let dec_outside = outside.join("dec.md");
    std::fs::write(&dec_outside, &dec_content).expect("outside decision");
    std::os::unix::fs::symlink(
        &dec_outside,
        ws_root.join("backlog/decisions/decision-1 - Adopt Fuse.md"),
    )
    .expect("records decision link");
    let sink = Arc::new(InMemoryAuditSink::new());
    let gate = gated_gate(
        "acme",
        POLICY,
        "rev-recidx",
        HostedLimits::default(),
        Arc::clone(&sink),
    );
    let alpha_project = ProjectContext::open(&alpha_root).expect("alpha project");
    let mut alpha_state =
        LocalApiState::new(alpha_project, "127.0.0.1", IpAddr::from([127, 0, 0, 1]))
            .with_hosted_gate(gate);
    alpha_state.mark_workspace_project("alpha".to_string(), manifest.clone());
    let records_context = ProjectContext {
        root: ws_root.clone(),
        backlog_dir_name: "backlog".to_string(),
        backlog_path: ws_root.join("backlog"),
        config_path: manifest.clone(),
        config_source: ConfigLocation::Folder,
        config: BacklogConfig::default(),
        config_written: false,
        checkout: None,
    };
    let records_state =
        LocalApiState::new(records_context, "127.0.0.1", IpAddr::from([127, 0, 0, 1]));
    let mut states: HashMap<String, LocalApiState> = HashMap::new();
    states.insert("alpha".to_string(), alpha_state);
    let ws_state = WorkspaceApiState::new(
        manifest,
        "backlog".to_string(),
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
    let (status, _, body) = call(
        app,
        "GET",
        Some("tok-alice-SECRET"),
        "/workspace/api/record-index",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.contains("FIX3RECIDXDOCMARKER"), "{body}");
    assert!(!body.contains("FIX3RECIDXDECMARKER"), "{body}");
    let _ = std::fs::remove_dir_all(&alpha_root);
    let _ = std::fs::remove_dir_all(&ws_root);
    let _ = std::fs::remove_dir_all(&outside);
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_gitmode_create_lock_escape_denied_hosted() {
    // Third fix wave P1-C: in git mode the project create lock
    // lives under the git common dir, outside the `.locks`
    // guard family; a `.git/backlog.md` symlink carried lock
    // creation outside the project root.
    {
        let root = copy_fixture("fix3-gitlock");
        let outside = temp_root("fix3-gitlock-outside");
        let config_path = root.join("backlog/config.yml");
        let text = std::fs::read_to_string(&config_path)
            .expect("config")
            .replace("filesystem_only: true", "filesystem_only: false");
        std::fs::write(&config_path, text).expect("git mode config");
        git(&root, &["init", "-q"]);
        std::os::unix::fs::symlink(&outside, root.join(".git/backlog.md"))
            .expect("git lock anchor link");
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
            "/api/tasks",
            Some("{\"title\":\"Fix3GitLock\"}"),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert_eq!(
            std::fs::read_dir(&outside).expect("outside").count(),
            0,
            "git-mode create lock created entries outside: {body}"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // Positive control: clean git mode still creates hosted.
    {
        let root = copy_fixture("fix3-gitlock-ok");
        let config_path = root.join("backlog/config.yml");
        let text = std::fs::read_to_string(&config_path)
            .expect("config")
            .replace("filesystem_only: true", "filesystem_only: false");
        std::fs::write(&config_path, text).expect("git mode config");
        git(&root, &["init", "-q"]);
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
            "/api/tasks",
            Some("{\"title\":\"Fix3GitLockOk\"}"),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

// ---- HDB-326: a hosted principal with read-only access to a
// decision keeps reading it but every review write (accept,
// reject, substitute) is denied with 403 Forbidden by the
// route-level WriteDecision gate before the store is touched,
// so the record on disk never changes. ----

#[tokio::test]
async fn ac2_readonly_decision_review_denied_hosted_hdb326() {
    let root = copy_fixture("decision-readonly-review");
    let decisions_dir = root.join("backlog/decisions");
    let decision_file = std::fs::read_dir(&decisions_dir)
        .expect("decisions dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("decision-1"))
        })
        .expect("seed decision file");
    let bytes_before = std::fs::read(&decision_file).expect("decision bytes");
    let sink = Arc::new(InMemoryAuditSink::new());
    let app = gated_app(
        &root,
        "acme",
        POLICY,
        HostedLimits::default(),
        Arc::clone(&sink),
    );
    // Reading is preserved for the read-only principal.
    let (status, _, body) = call(
        app.clone(),
        "GET",
        Some("tok-alice-SECRET"),
        "/api/decisions/decision-1",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("Fuse"), "{body}");
    // Accept, reject and substitute answer the real denial for a
    // principal who can read the record but cannot write it: 403
    // Forbidden from the hosted guard, before the store is touched.
    let mut denied_body = String::new();
    for payload in [
        r#"{"status":"accepted","resolutionReason":"Sin permiso HDB-326"}"#,
        r#"{"status":"rejected","resolutionReason":"Sin permiso HDB-326"}"#,
        r#"{"status":"superseded","supersededBy":"decision-1","resolutionReason":"Sin permiso HDB-326"}"#,
    ] {
        let (status, _, body) = call(
            app.clone(),
            "PUT",
            Some("tok-alice-SECRET"),
            "/api/decisions/decision-1",
            Some(payload),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        denied_body = body;
    }
    // No existence oracle (HDB-326 correction): a nonexistent
    // decision answers the same route-gate 403 with the same body
    // as an existing decision the principal may not write, and no
    // file appears for the invented ID.
    let (status, _, body) = call(
        app.clone(),
        "PUT",
        Some("tok-alice-SECRET"),
        "/api/decisions/decision-9999",
        Some(r#"{"status":"accepted","resolutionReason":"Sin permiso HDB-326"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body, denied_body, "missing decision must not differ");
    assert!(
        !std::fs::read_dir(&decisions_dir)
            .expect("decisions dir")
            .filter_map(Result::ok)
            .any(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with("decision-9999")),
        "403 must not create the invented decision"
    );
    // A principal without decision write access at all (bob has no
    // ReadDecision either) is denied by the same route-level write
    // gate with the same 403; neither response touches the store.
    let (status, _, body) = call(
        app.clone(),
        "PUT",
        Some("tok-bob-SECRET"),
        "/api/decisions/decision-1",
        Some(r#"{"status":"accepted","resolutionReason":"Sin permiso HDB-326"}"#),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let bytes_after = std::fs::read(&decision_file).expect("decision bytes after");
    assert_eq!(bytes_before, bytes_after);
    let _ = std::fs::remove_dir_all(&root);
}
