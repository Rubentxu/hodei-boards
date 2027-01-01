//! Corpus and evidence seam tests: subdir symlinks cannot
//! enter the hosted corpus, and exports and evidence
//! records stay confined to the project root without
//! path leaks.

use super::*;

// ---- HDB-33 fourth fix wave: hosted corpus/export seam ----

#[cfg(unix)]
async fn corpus_service(root: &Path) -> (Arc<HostedQueryService>, VerifiedContext, TrustedScope) {
    use hodei_boards::registry::{RegisterProject, RegisterSource, RegistryService};
    use hodei_boards_core::{AuthorityMode, CanonicalLocation, SourceCapabilities, SourceId};
    use hodei_boards_store::registry::InMemoryRegistryStore;
    let authorizer = effective("rev-hdb33", POLICY);
    let registry = Arc::new(RegistryService::new(
        Arc::new(InMemoryRegistryStore::new()),
        Arc::new(InMemoryAuditSink::new()),
    ));
    let loader = Arc::new(FilesystemCorpusLoader::new());
    loader.insert(&source_hrn("acme"), root.to_path_buf());
    let service = Arc::new(HostedQueryService::new(
        authorizer,
        Arc::clone(&registry),
        loader,
    ));
    let ctx = context_for("tok-alice-SECRET").await;
    let source_id = SourceId::new("src-main").expect("source id");
    registry
        .register_source(
            &ctx,
            RegisterSource {
                source_id: source_id.clone(),
                canonical_location: CanonicalLocation::new("mem://acme/src-main").expect("loc"),
                authority_mode: AuthorityMode::Owner,
                capabilities: SourceCapabilities::read_write(),
            },
        )
        .expect("register source");
    registry
        .register_project(
            &ctx,
            RegisterProject {
                project_path: "proj-main".to_string(),
                name: "proj-main".to_string(),
                owner_source: source_id,
                repositories: vec![],
            },
        )
        .expect("register project");
    let scope = service
        .scope_for_source(&ctx, &source_hrn("acme"))
        .expect("scope");
    (service, ctx, scope)
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_corpus_subdir_symlink_outside_denied_hosted_export_search_mcp() {
    // Fourth fix wave P1-1: `docs/link` -> outside entered the
    // FilesystemCorpusLoader corpus because the retain only
    // refused a symlinked final file while the walker follows
    // symlinked subdirectories. The shared canonical criterion
    // at the loader now drops it for corpus-load, service
    // list/search/export, HTTP export/search and hosted MCP.
    {
        use hodei_boards_backlog::search::{SearchTypes, TaskFilterOptions};
        let root = copy_fixture("fix4-corpus-doc");
        let outside = temp_root("fix4-corpus-doc-outside");
        let mut content =
            std::fs::read_to_string(root.join("backlog/docs/doc-1 - Architecture.md"))
                .expect("doc-1");
        content = content.replace("title: Architecture", "title: FIX4CORPUSDOCTITLE");
        content.push_str("\nFIX4CORPUSDOCBODYMARKER\n");
        std::fs::write(outside.join("doc-1 - Architecture.md"), &content).expect("outside doc");
        std::fs::remove_file(root.join("backlog/docs/doc-1 - Architecture.md"))
            .expect("remove doc-1");
        std::os::unix::fs::symlink(&outside, root.join("backlog/docs/link")).expect("subdir link");
        let (service, ctx, scope) = corpus_service(&root).await;
        let project = ProjectContext::open(&root).expect("project");
        let corpus = service.load_for_export(&scope).expect("corpus");
        assert!(
            !corpus
                .documents
                .iter()
                .any(|d| d.raw_content.contains("FIX4CORPUSDOCBODYMARKER")),
            "corpus-load leaked subdir doc"
        );
        let docs = service.list_documents(&ctx, &scope).expect("list");
        assert!(
            !docs
                .iter()
                .any(|d| d.raw_content.contains("FIX4CORPUSDOCBODYMARKER")
                    || d.title.contains("FIX4CORPUSDOCTITLE")),
            "service list leaked subdir doc"
        );
        let hits = service
            .search(
                &ctx,
                &scope,
                "FIX4CORPUSDOCBODYMARKER",
                SearchTypes {
                    task: false,
                    document: true,
                    decision: false,
                },
                &TaskFilterOptions::default(),
                None,
            )
            .expect("search");
        let hits_text = format!("{hits:?}");
        assert!(
            !hits_text.contains("FIX4CORPUSDOCTITLE")
                && !hits.iter().any(|h| h
                    .matches
                    .iter()
                    .any(|m| m.value.contains("FIX4CORPUSDOCBODYMARKER"))),
            "service search leaked subdir doc: {hits_text}"
        );
        let export = service.export(&ctx, &scope, &project, &corpus);
        let exp_text = export.snapshot.to_string();
        assert!(
            !exp_text.contains("FIX4CORPUSDOCBODYMARKER")
                && !exp_text.contains("FIX4CORPUSDOCTITLE"),
            "service export leaked subdir doc"
        );
        // HTTP hosted export + search over the same service.
        {
            use hodei_boards::interfaces::http::{router as http_router, HttpState};
            use hodei_boards::registry::RegistryService;
            use hodei_boards_store::registry::InMemoryRegistryStore as MemStore;
            let state = HttpState::new(
                Arc::new(TestAuthenticator) as Arc<dyn PrincipalAuthenticator>,
                service.authorizer(),
                Arc::new(RegistryService::new(
                    Arc::new(MemStore::new()),
                    Arc::new(InMemoryAuditSink::new()),
                )),
            )
            .with_hosted_service(Arc::clone(&service))
            .with_hosted_project(project.clone());
            let app = http_router(state);
            let (status, _, body) = call(
                app.clone(),
                "GET",
                Some("tok-alice-SECRET"),
                "/sources/acme/src-main/export",
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(
                !body.contains("FIX4CORPUSDOCBODYMARKER") && !body.contains("FIX4CORPUSDOCTITLE"),
                "http export leaked subdir doc: {body}"
            );
            let (status, _, body) = call(
                app,
                "GET",
                Some("tok-alice-SECRET"),
                "/sources/acme/src-main/search?q=FIX4CORPUSDOCBODYMARKER&type=document",
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(
                !body.contains("FIX4CORPUSDOCBODYMARKER") && !body.contains("FIX4CORPUSDOCTITLE"),
                "http search leaked subdir doc: {body}"
            );
        }
        // Hosted MCP document_search over the same service.
        {
            use hodei_boards::interfaces::mcp::{call_hosted_tool, HostedToolCall};
            let callobj = HostedToolCall {
                source_hrn: source_hrn("acme").canonical(),
                name: "document_search".to_string(),
                arguments: serde_json::json!({"query": "FIX4CORPUSDOCBODYMARKER"}),
            };
            let value = call_hosted_tool(
                &TestAuthenticator,
                &Credentials::bearer("tok-alice-SECRET"),
                &service,
                callobj,
            )
            .await
            .expect("mcp search");
            let text = value.to_string();
            assert!(
                !text.contains("FIX4CORPUSDOCTITLE") && !text.contains("FIX4CORPUSDOCBODYMARKER"),
                "mcp search leaked subdir doc: {text}"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // Decisions share the uniform criterion at the same loader
    // (the walker is flat; the retain is the same function).
    {
        let root = copy_fixture("fix4-corpus-dec");
        let outside = temp_root("fix4-corpus-dec-outside");
        let mut content =
            std::fs::read_to_string(root.join("backlog/decisions/decision-1 - Adopt Fuse.md"))
                .expect("decision-1");
        content = content.replace("title: Adopt Fuse", "title: FIX4CORPUSDECTITLE");
        content.push_str("\nFIX4CORPUSDECBODYMARKER\n");
        std::fs::write(outside.join("decision-1 - Adopt Fuse.md"), &content)
            .expect("outside decision");
        std::fs::remove_file(root.join("backlog/decisions/decision-1 - Adopt Fuse.md"))
            .expect("remove decision-1");
        std::os::unix::fs::symlink(&outside, root.join("backlog/decisions/link"))
            .expect("subdir link");
        let (service, ctx, scope) = corpus_service(&root).await;
        let project = ProjectContext::open(&root).expect("project");
        let corpus = service.load_for_export(&scope).expect("corpus");
        assert!(
            !corpus
                .decisions
                .iter()
                .any(|d| d.raw_content.contains("FIX4CORPUSDECBODYMARKER")),
            "corpus-load leaked subdir decision"
        );
        let export = service.export(&ctx, &scope, &project, &corpus);
        let exp_text = export.snapshot.to_string();
        assert!(
            !exp_text.contains("FIX4CORPUSDECBODYMARKER")
                && !exp_text.contains("FIX4CORPUSDECTITLE"),
            "service export leaked subdir decision"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // Positive control: a clean corpus still serves doc-1, its
    // title in search/export, and a real-subdirectory document
    // created through the hosted compat API still writes (201).
    {
        let root = copy_fixture("fix4-corpus-ok");
        let (service, ctx, scope) = corpus_service(&root).await;
        let project = ProjectContext::open(&root).expect("project");
        let corpus = service.load_for_export(&scope).expect("corpus");
        assert!(
            corpus
                .documents
                .iter()
                .any(|d| d.id == "doc-1" && d.raw_content.contains("Architecture")),
            "clean corpus lost doc-1"
        );
        let export = service.export(&ctx, &scope, &project, &corpus);
        assert!(
            export.snapshot.to_string().contains("Architecture"),
            "clean export lost doc-1"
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
            "/api/docs",
            Some("{\"title\":\"Fix4RealSubdir\",\"path\":\"realnew\",\"content\":\"ok\"}"),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_hosted_export_milestone_symlink_outside_denied_hosted() {
    // Fourth fix wave P1-2: hosted_export listed active
    // milestones straight from the project with no confinement
    // filter, so a symlinked milestone file served outside
    // content in the export snapshot.
    {
        let root = copy_fixture("fix4-expms");
        let outside = temp_root("fix4-expms-outside");
        let ms_dir = root.join("backlog/milestones");
        let first = std::fs::read_dir(&ms_dir)
            .expect("milestones")
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .find(|n| n.ends_with(".md"))
            .expect("a milestone file");
        let src_path = ms_dir.join(&first);
        let mut content = std::fs::read_to_string(&src_path).expect("milestone");
        content.push_str("\nFIX4EXPMSMILEMARKER\n");
        let victim = outside.join("ms.md");
        std::fs::write(&victim, &content).expect("outside milestone");
        std::fs::remove_file(&src_path).expect("remove milestone");
        std::os::unix::fs::symlink(&victim, &src_path).expect("milestone link");
        let (service, ctx, scope) = corpus_service(&root).await;
        let project = ProjectContext::open(&root).expect("project");
        let corpus = service.load_for_export(&scope).expect("corpus");
        let export = service.export(&ctx, &scope, &project, &corpus);
        assert!(
            !export.snapshot.to_string().contains("FIX4EXPMSMILEMARKER"),
            "hosted export served symlinked-milestone outside content"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // Positive control: a clean export still includes milestones.
    {
        let root = copy_fixture("fix4-expms-ok");
        let (service, ctx, scope) = corpus_service(&root).await;
        let project = ProjectContext::open(&root).expect("project");
        let corpus = service.load_for_export(&scope).expect("corpus");
        let export = service.export(&ctx, &scope, &project, &corpus);
        assert_eq!(
            export
                .coverage
                .included
                .get("milestones")
                .copied()
                .unwrap_or(0),
            export
                .snapshot
                .get("milestones")
                .and_then(|v| v.as_array())
                .map_or(0, Vec::len),
            "clean export milestone count mismatch"
        );
        assert!(
            export
                .coverage
                .included
                .get("milestones")
                .copied()
                .unwrap_or(0)
                >= 1,
            "clean export lost all milestones: {export:?}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_evidence_record_symlink_no_path_leak_hosted() {
    // Fourth fix wave P3: a symlinked evidence record file made
    // the gated GET answer 500 carrying the absolute server
    // path. Hosted-side it now answers the uniform 404 (same as
    // an escaped `.evidence` directory) with no path and no
    // content; the hosted write stays 503 and the victim is
    // byte-identical.
    {
        let root = copy_fixture("fix4-evidence-file");
        let outside = temp_root("fix4-evidence-file-outside");
        let victim = outside.join("victim.json");
        std::fs::write(&victim, "FIX4EVIDENCEVICTIMORIGINAL\n").expect("victim");
        let before = std::fs::read(&victim).expect("victim before");
        std::fs::create_dir_all(root.join("backlog/.evidence")).expect(".evidence");
        std::os::unix::fs::symlink(&victim, root.join("backlog/.evidence/TASK-1.json"))
            .expect("record link");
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
            "/api/tasks/TASK-1/evidence",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(body.contains("Task not found"), "{body}");
        assert!(
            !body.contains("FIX4EVIDENCEVICTIMORIGINAL"),
            "evidence read served outside record: {body}"
        );
        assert!(
            !body.contains(&root.display().to_string())
                && !body.contains(&victim.display().to_string())
                && !body.contains(&outside.display().to_string()),
            "evidence error leaked a server path: {body}"
        );
        let (status, _, body) = call(
            app,
            "POST",
            Some("tok-alice-SECRET"),
            "/api/tasks/TASK-1/evidence",
            Some("{\"criterionIndex\":1,\"result\":\"pass\",\"producer\":\"fix4\",\"method\":\"manual\"}"),
        )
        .await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
        assert_eq!(
            std::fs::read(&victim).expect("victim after"),
            before,
            "evidence write touched the outside victim"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // Positive control: a clean gated read answers 200 with no
    // evidence yet (missing record file is not an escape).
    {
        let root = copy_fixture("fix4-evidence-ok");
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
            "/api/tasks/TASK-1/evidence",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_run_receipts_record_symlink_no_path_leak_hosted() {
    // R12-RUN: the runs endpoint reads the same evidence record file
    // as the evidence read, so it applies the same record-file
    // defense. A symlinked evidence record escaping the project root
    // answers the uniform 404 with no path and no outside content.
    {
        let root = copy_fixture("fix4-evidence-file");
        let outside = temp_root("fix4-runs-file-outside");
        let victim = outside.join("victim.json");
        std::fs::write(&victim, "FIX4RUNSVICTIMORIGINAL\n").expect("victim");
        std::fs::create_dir_all(root.join("backlog/.evidence")).expect(".evidence");
        std::os::unix::fs::symlink(&victim, root.join("backlog/.evidence/TASK-1.json"))
            .expect("record link");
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
            "/api/tasks/TASK-1/runs",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
        assert!(body.contains("Task not found"), "{body}");
        assert!(
            !body.contains("FIX4RUNSVICTIMORIGINAL"),
            "run receipts read served outside record: {body}"
        );
        assert!(
            !body.contains(&root.display().to_string())
                && !body.contains(&victim.display().to_string())
                && !body.contains(&outside.display().to_string()),
            "run receipts error leaked a server path: {body}"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
    // Positive control: a clean gated read answers 200 with no
    // receipts yet (missing record file is not an escape).
    {
        let root = copy_fixture("fix4-runs-ok");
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
            "/api/tasks/TASK-1/runs",
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

// ---- HDB-33 fifth fix wave: record-family, MCP root, artifact oracle ----

#[cfg(unix)]
#[tokio::test]
async fn ac2_project_file_record_family_fail_closed_hosted() {
    // Fifth fix wave F2: a file under a record-owned directory
    // (evidence, locks, milestones, archived milestones/drafts,
    // legacy completed tasks) must fail closed on project-file
    // unless an authorized record owner matches it.
    let root = copy_fixture("fix5-project-file-family");
    let sink = Arc::new(InMemoryAuditSink::new());
    let app = gated_app(
        &root,
        "acme",
        POLICY,
        HostedLimits::default(),
        Arc::clone(&sink),
    );
    // Control: authorized task file stays readable.
    let (status, _, body) = call(
        app.clone(),
        "GET",
        Some("tok-alice-SECRET"),
        "/api/project-file?path=backlog%2Ftasks%2Ftask-1%20-%20Alpha.md",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Withheld task evidence record: endpoint 403, project-file 404.
    let evidence_dir = root.join("backlog/.evidence");
    std::fs::create_dir_all(&evidence_dir).expect("evidence dir");
    std::fs::write(
        evidence_dir.join("TASK-2.json"),
        r#"{"schemaVersion":1,"taskId":"TASK-2","records":[{"note":"FIX5WITHHELDEVIDENCE"}]}"#,
    )
    .expect("evidence file");
    let (status, _, body) = call(
        app.clone(),
        "GET",
        Some("tok-alice-SECRET"),
        "/api/tasks/TASK-2/evidence",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let locks = root.join("backlog/.locks");
    std::fs::create_dir_all(&locks).expect("locks dir");
    std::fs::write(locks.join("task-TASK-2.lock"), "FIX5LOCKMARKER").expect("lock");
    let milestones = root.join("backlog/milestones");
    std::fs::write(
        milestones.join("m-9 - Hidden.md"),
        "---\nid: m-9\ntitle: Hidden\n---\n\nFIX5MILEMARKER\n",
    )
    .expect("milestone");
    let archived_milestones = root.join("backlog/archive/milestones");
    std::fs::create_dir_all(&archived_milestones).expect("archive milestones");
    std::fs::write(
        archived_milestones.join("m-8 - Hidden.md"),
        "---\nid: m-8\ntitle: Hidden\n---\n\nFIX5ARCHMILEMARKER\n",
    )
    .expect("archived milestone");
    let archived_drafts = root.join("backlog/archive/drafts");
    std::fs::create_dir_all(&archived_drafts).expect("archive drafts");
    std::fs::write(
        archived_drafts.join("draft-9 - Hidden.md"),
        "---\nid: DRAFT-9\ntitle: Hidden\n---\n\nFIX5ARCHDRAFTMARKER\n",
    )
    .expect("archived draft");
    let completed = root.join("backlog/completed");
    std::fs::create_dir_all(&completed).expect("completed");
    let mut hidden_task =
        std::fs::read_to_string(root.join("backlog/tasks/task-2 - Beta.md")).expect("task-2");
    hidden_task = hidden_task
        .replace("id: TASK-2", "id: TASK-20")
        .replace("title: Beta", "title: Hidden");
    hidden_task.push_str("\nFIX5COMPLETEDMARKER\n");
    std::fs::write(completed.join("task-20 - Hidden.md"), &hidden_task).expect("completed task");

    for (path, marker) in [
        ("backlog%2F.evidence%2FTASK-2.json", "FIX5WITHHELDEVIDENCE"),
        ("backlog%2F.locks%2Ftask-TASK-2.lock", "FIX5LOCKMARKER"),
        (
            "backlog%2Fmilestones%2Fm-9%20-%20Hidden.md",
            "FIX5MILEMARKER",
        ),
        (
            "backlog%2Farchive%2Fmilestones%2Fm-8%20-%20Hidden.md",
            "FIX5ARCHMILEMARKER",
        ),
        (
            "backlog%2Farchive%2Fdrafts%2Fdraft-9%20-%20Hidden.md",
            "FIX5ARCHDRAFTMARKER",
        ),
        (
            "backlog%2Fcompleted%2Ftask-20%20-%20Hidden.md",
            "FIX5COMPLETEDMARKER",
        ),
    ] {
        let (status, _, body) = call(
            app.clone(),
            "GET",
            Some("tok-alice-SECRET"),
            &format!("/api/project-file?path={path}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert!(!body.contains(marker), "project-file leaked {path}: {body}");
    }
    // The editor-open surface shares the same gate and fails closed.
    let (status, _, body) = call(
        app.clone(),
        "POST",
        Some("tok-alice-SECRET"),
        "/api/project-file/open-in-editor",
        Some("{\"path\":\"backlog/.evidence/TASK-2.json\"}"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!body.contains("FIX5WITHHELDEVIDENCE"), "{body}");
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_mcp_evidence_list_confined_project_root_and_legacy_completed() {
    // Fifth fix wave F1: the hosted MCP evidence store derives from
    // the configured project root (never from task file-path
    // ancestors), stays inside the root, and supports the legacy
    // `completed/` layout.
    use hodei_boards::interfaces::mcp::{call_hosted_tool, HostedToolCall};

    fn add_note_evidence(root: &Path, note: &str) {
        let project = ProjectContext::open(root).expect("project");
        let tasks = hodei_boards_backlog::task::load_all_tasks(&project).expect("load tasks");
        let task = tasks
            .into_iter()
            .find(|task| task.id == "TASK-1")
            .expect("TASK-1");
        hodei_boards::task_evidence::add_support(
            &project,
            &task,
            hodei_boards::task_evidence::AddSupportInput {
                criterion: hodei_boards::task_evidence::CriterionSelector::Index(1),
                producer: "fix5".to_string(),
                method: "manual".to_string(),
                knowledge_class: hodei_boards_core::KnowledgeClass::Declared,
                result: Some(hodei_boards_core::ExecutionResult::Pass),
                run_command: None,
                code_revision: None,
                artifacts: Vec::new(),
                note: Some(note.to_string()),
                recorded_at: 1_700_000_000,
            },
        )
        .expect("add support");
    }

    let tool_call = |task_id: &str| HostedToolCall {
        source_hrn: source_hrn("acme").canonical(),
        name: "task_evidence_list".to_string(),
        arguments: serde_json::json!({ "taskId": task_id }),
    };

    // Escape: ancestor directory named `tasks` outside the project
    // root with an outside `.evidence` store. The configured root
    // is <base>/tasks/proj, so the outside store is never read.
    {
        let base = temp_root("fix5-mcp-ancestor");
        let copied = copy_fixture("fix5-mcp-ancestor-proj");
        std::fs::create_dir_all(base.join("tasks")).expect("tasks ancestor");
        let root = base.join("tasks").join("proj");
        std::fs::rename(&copied, &root).expect("move project under tasks");
        add_note_evidence(&root, "FIX5MCPOUTSIDEEVIDENCEMARKER");
        std::fs::rename(root.join("backlog/.evidence"), base.join(".evidence"))
            .expect("move evidence outside");
        let completed = root.join("backlog/completed");
        std::fs::create_dir_all(&completed).expect("completed");
        std::fs::rename(
            root.join("backlog/tasks/task-1 - Alpha.md"),
            completed.join("task-1 - Legacy.md"),
        )
        .expect("legacy task");
        let (service, _ctx, _scope) = corpus_service(&root).await;
        let value = call_hosted_tool(
            &TestAuthenticator,
            &Credentials::bearer("tok-alice-SECRET"),
            &service,
            tool_call("TASK-1"),
        )
        .await
        .expect("visible task evidence view");
        let text = value.to_string();
        assert!(
            !text.contains("FIX5MCPOUTSIDEEVIDENCEMARKER"),
            "hosted MCP evidence read outside the configured root: {text}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    // Legacy `completed/` layout inside the root still serves the
    // in-root evidence store.
    {
        let root = copy_fixture("fix5-mcp-legacy");
        add_note_evidence(&root, "FIX5MCPINSIDEEVIDENCEMARKER");
        let completed = root.join("backlog/completed");
        std::fs::create_dir_all(&completed).expect("completed");
        std::fs::rename(
            root.join("backlog/tasks/task-1 - Alpha.md"),
            completed.join("task-1 - Legacy.md"),
        )
        .expect("legacy task");
        let (service, _ctx, _scope) = corpus_service(&root).await;
        let value = call_hosted_tool(
            &TestAuthenticator,
            &Credentials::bearer("tok-alice-SECRET"),
            &service,
            tool_call("TASK-1"),
        )
        .await
        .expect("legacy completed task evidence view");
        let text = value.to_string();
        assert!(
            text.contains("FIX5MCPINSIDEEVIDENCEMARKER"),
            "legacy completed task did not read in-root evidence: {text}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    // A symlinked `.evidence` directory outside the root fails
    // closed instead of serving the outside record.
    {
        let root = copy_fixture("fix5-mcp-link");
        let outside = temp_root("fix5-mcp-link-out");
        add_note_evidence(&root, "FIX5MCPLINKMARKER");
        let outside_store = outside.join("store");
        std::fs::rename(root.join("backlog/.evidence"), &outside_store)
            .expect("move store outside");
        std::os::unix::fs::symlink(&outside_store, root.join("backlog/.evidence"))
            .expect("store symlink");
        let (service, _ctx, _scope) = corpus_service(&root).await;
        let error = call_hosted_tool(
            &TestAuthenticator,
            &Credentials::bearer("tok-alice-SECRET"),
            &service,
            tool_call("TASK-1"),
        )
        .await
        .expect_err("symlinked evidence directory must fail closed");
        let text = error.to_string();
        assert!(!text.contains("FIX5MCPLINKMARKER"), "{text}");
        assert!(!text.contains(&root.display().to_string()), "{text}");
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn ac2_hosted_evidence_artifact_locator_confined_hosted() {
    // Fifth fix wave F3: artifact locators outside the root
    // (absolute, `..`, or a planted symlink) never stat the
    // external path and always report unavailable, while an
    // in-root relative artifact still resolves.
    let root = copy_fixture("fix5-artifact");
    let outside = temp_root("fix5-artifact-out");
    let outside_file = outside.join("artifact.txt");
    std::fs::write(&outside_file, "outside artifact").expect("outside artifact");
    let outside_name = outside
        .file_name()
        .expect("outside name")
        .to_string_lossy()
        .to_string();
    std::fs::write(root.join("fix5-inroot.txt"), "in-root artifact").expect("in-root artifact");
    std::os::unix::fs::symlink(&outside_file, root.join("fix5-link.txt"))
        .expect("artifact symlink");

    let project = ProjectContext::open(&root).expect("project");
    let tasks = hodei_boards_backlog::task::load_all_tasks(&project).expect("load tasks");
    let task = tasks
        .into_iter()
        .find(|task| task.id == "TASK-1")
        .expect("TASK-1");
    for (artifact, note) in [
        ("/etc/hostname".to_string(), "FIX5ABS"),
        ("/nonexistent-fix5-artifact-xyz".to_string(), "FIX5MISS"),
        (format!("../{outside_name}/artifact.txt"), "FIX5DOTDOT"),
        ("fix5-link.txt".to_string(), "FIX5SYMLINK"),
        ("fix5-inroot.txt".to_string(), "FIX5INROOT"),
    ] {
        hodei_boards::task_evidence::add_support(
            &project,
            &task,
            hodei_boards::task_evidence::AddSupportInput {
                criterion: hodei_boards::task_evidence::CriterionSelector::Index(1),
                producer: "fix5".to_string(),
                method: "manual".to_string(),
                knowledge_class: hodei_boards_core::KnowledgeClass::Declared,
                result: Some(hodei_boards_core::ExecutionResult::Pass),
                run_command: None,
                code_revision: None,
                artifacts: vec![artifact],
                note: Some(note.to_string()),
                recorded_at: 1_700_000_000,
            },
        )
        .expect("add support");
    }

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
        "/api/tasks/TASK-1/evidence",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let value: serde_json::Value = serde_json::from_str(&body).expect("evidence report json");
    let mut observed = BTreeMap::new();
    for criterion in value["criteria"].as_array().expect("criteria") {
        for support in criterion["supports"].as_array().into_iter().flatten() {
            let note = support["record"]["note"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let derived = support["derivedState"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            observed.insert(note, derived);
        }
    }
    for note in ["FIX5ABS", "FIX5MISS", "FIX5DOTDOT", "FIX5SYMLINK"] {
        assert_eq!(
            observed.get(note).map(String::as_str),
            Some("not-available"),
            "{note} derived state must not reveal external existence: {observed:?}"
        );
    }
    assert_eq!(
        observed.get("FIX5INROOT").map(String::as_str),
        Some("available"),
        "{observed:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}
