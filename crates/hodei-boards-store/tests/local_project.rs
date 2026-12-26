//! Managed local project journeys (HDB-70 / DIST-LOC1): create and
//! edit outside any Git tree, restart recovery, Markdown
//! export/import round-trip, and per-profile confirmation points.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hodei_boards_store::local_project::{
    ChecklistEntry, LocalProject, LocalProjectError, LocalProjectParams, NewTask, TaskEdit,
};
use hodei_boards_store::{OperationState, SourceProfile};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_root(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("hdb70-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn source(name: &str) -> String {
    format!("hrn:hodei:boards:global:acme:BacklogSource/{name}")
}

fn params(slug: &str, profile: SourceProfile) -> LocalProjectParams {
    LocalProjectParams {
        slug: slug.to_string(),
        source_key: source(&format!("local-{slug}")),
        profile,
        ref_name: None,
        task_prefix: None,
        writer_id: "tester".to_string(),
    }
}

fn dir_entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[tokio::test]
async fn create_edit_and_restart_without_repo_files() {
    let base = temp_root("restart");
    let repo = base.join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    let root = base.join("data").join("projects").join("demo");

    let project = LocalProject::create(&root, params("demo", SourceProfile::ServiceManaged))
        .expect("create project");
    let first = project
        .create_task(NewTask {
            title: "First task".to_string(),
            description: Some("First description".to_string()),
            notes: Some("remember the milk".to_string()),
            acceptance_criteria: vec![
                ChecklistEntry::new("criterion one", true),
                ChecklistEntry::from("criterion two"),
            ],
            ..NewTask::default()
        })
        .await
        .expect("create first");
    assert_eq!(first.state, OperationState::Confirmed);
    assert_eq!(first.profile, SourceProfile::ServiceManaged);
    assert_eq!(first.publication_state, "pending");
    assert_eq!(first.confirmed_ref_value.as_deref(), Some("boards:1"));

    let second = project
        .create_task(NewTask {
            title: "Second task".to_string(),
            dependencies: vec!["TASK-1".to_string()],
            ..NewTask::default()
        })
        .await
        .expect("create second");
    assert_eq!(second.confirmed_ref_value.as_deref(), Some("boards:2"));

    let edited = project
        .edit_task(
            "task-1",
            TaskEdit {
                title: Some("First task, revised".to_string()),
                notes: Some("updated note".to_string()),
                acceptance_criteria: Some(vec![
                    ChecklistEntry::new("criterion one", true),
                    ChecklistEntry::new("criterion two", true),
                    ChecklistEntry::from("criterion three"),
                ]),
                ..TaskEdit::default()
            },
        )
        .await
        .expect("edit first");
    assert_eq!(edited.state, OperationState::Confirmed);
    assert_eq!(edited.confirmed_ref_value.as_deref(), Some("boards:3"));
    drop(project);

    // Restart: reopening the same personal root recovers everything.
    let reopened = LocalProject::open(&root).expect("reopen after restart");
    let snapshot = reopened
        .get_task("TASK-1")
        .expect("read first")
        .expect("first exists");
    assert_eq!(snapshot.title, "First task, revised");
    assert_eq!(snapshot.description.as_deref(), Some("First description"));
    assert_eq!(snapshot.notes.as_deref(), Some("updated note"));
    assert_eq!(
        snapshot.acceptance_criteria,
        vec![
            ChecklistEntry::new("criterion one", true),
            ChecklistEntry::new("criterion two", true),
            ChecklistEntry::new("criterion three", false),
        ]
    );
    let second_snapshot = reopened
        .get_task("TASK-2")
        .expect("read second")
        .expect("second exists");
    assert_eq!(second_snapshot.dependencies, vec!["TASK-1".to_string()]);
    let listed = reopened.list_tasks().expect("list");
    assert_eq!(
        listed.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
        vec!["TASK-1", "TASK-2"]
    );

    // Nothing was written into the repository directory.
    assert_eq!(dir_entries(&repo), Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&base);
}

const FOREIGN_DOC: &str = "---\nid: TASK-9\ntitle: Foreign task\nstatus: To Do\ncreated_date: 2026-01-01\ncustom_field: keep-me\ndependencies:\n  - TASK-1\n---\n\n## Description\n\nForeign body.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] foreign criterion\n<!-- AC:END -->\n\n## Custom Section\n\nsecret sauce\n";

#[tokio::test]
async fn export_reimport_preserves_dependencies_unknowns_and_never_duplicates() {
    let base = temp_root("roundtrip");
    let root_a = base.join("data-a").join("projects").join("alpha");
    let project_a = LocalProject::create(&root_a, params("alpha", SourceProfile::ServiceManaged))
        .expect("create A");
    project_a
        .create_task(NewTask {
            title: "Base task".to_string(),
            ..NewTask::default()
        })
        .await
        .expect("create base");
    project_a
        .create_task(NewTask {
            title: "Dependent task".to_string(),
            dependencies: vec!["TASK-1".to_string()],
            ..NewTask::default()
        })
        .await
        .expect("create dependent");

    // A foreign document with an unknown frontmatter field and an
    // unknown body section enters verbatim through import.
    let inbox = base.join("inbox");
    std::fs::create_dir_all(inbox.join("tasks")).expect("inbox");
    std::fs::write(inbox.join("tasks").join("foreign.md"), FOREIGN_DOC).expect("seed foreign");
    let first_import = project_a
        .import_markdown(&inbox)
        .await
        .expect("import foreign");
    assert_eq!(first_import.created, vec!["TASK-9".to_string()]);

    // A preserving edit must not drop the unknown field or section.
    project_a
        .edit_task(
            "TASK-9",
            TaskEdit {
                title: Some("Foreign task, edited".to_string()),
                ..TaskEdit::default()
            },
        )
        .await
        .expect("edit foreign");
    let edited = project_a
        .get_task("TASK-9")
        .expect("read foreign")
        .expect("foreign exists");
    assert!(edited.document.contains("custom_field: keep-me"));
    assert!(edited
        .document
        .contains("## Custom Section\n\nsecret sauce"));

    let export_dir = base.join("exported");
    let export = project_a.export_markdown(&export_dir).expect("export");
    assert_eq!(export.task_ids, vec!["TASK-1", "TASK-2", "TASK-9"]);
    let exported_foreign =
        std::fs::read_to_string(export_dir.join("tasks").join("task-9.md")).expect("read export");
    assert!(exported_foreign.contains("custom_field: keep-me"));
    assert!(exported_foreign.contains("## Custom Section"));
    assert!(exported_foreign.contains("- TASK-1"));

    // Reimport into a fresh project: everything is created once,
    // with dependencies and unknown sections intact.
    let root_b = base.join("data-b").join("projects").join("beta");
    let project_b = LocalProject::create(&root_b, params("beta", SourceProfile::ServiceManaged))
        .expect("create B");
    let import_b = project_b
        .import_markdown(&export_dir)
        .await
        .expect("import into B");
    assert_eq!(import_b.created, vec!["TASK-1", "TASK-2", "TASK-9"]);
    assert!(import_b.updated.is_empty());
    assert!(import_b.unchanged.is_empty());
    let dependent_b = project_b
        .get_task("TASK-2")
        .expect("read dependent in B")
        .expect("dependent exists in B");
    assert_eq!(dependent_b.dependencies, vec!["TASK-1".to_string()]);
    let foreign_b = project_b
        .get_task("TASK-9")
        .expect("read foreign in B")
        .expect("foreign exists in B");
    assert!(foreign_b
        .document
        .contains("## Custom Section\n\nsecret sauce"));
    assert_eq!(foreign_b.title, "Foreign task, edited");

    // Second import of the same tree duplicates nothing.
    let again_b = project_b
        .import_markdown(&export_dir)
        .await
        .expect("second import");
    assert!(again_b.created.is_empty());
    assert!(again_b.updated.is_empty());
    assert_eq!(again_b.unchanged, vec!["TASK-1", "TASK-2", "TASK-9"]);
    assert_eq!(project_b.list_tasks().expect("list B").len(), 3);

    // And reimporting into the source project is likewise a no-op.
    let again_a = project_a
        .import_markdown(&export_dir)
        .await
        .expect("reimport into A");
    assert_eq!(again_a.unchanged.len(), 3);
    assert!(again_a.created.is_empty() && again_a.updated.is_empty());

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn profiles_confirm_at_their_own_point_and_export_keeps_authority() {
    let base = temp_root("profiles");

    // ExternalRemote: the mutation stays Prepared until the caller
    // presents the Git commit and ref value observed on the remote.
    let root_e = base.join("data-e").join("projects").join("ext");
    let external = LocalProject::create(&root_e, params("ext", SourceProfile::ExternalRemote))
        .expect("create external");
    let prepared = external
        .create_task(NewTask {
            title: "Remote task".to_string(),
            ..NewTask::default()
        })
        .await
        .expect("prepare remote task");
    assert_eq!(prepared.state, OperationState::Prepared);
    assert_eq!(prepared.profile, SourceProfile::ExternalRemote);
    assert_eq!(external.confirmed_head().await.expect("head"), None);

    let confirmed = external
        .confirm_git_ref(&prepared.idempotency_key, "commit-ext-1", "ref-ext-1")
        .await
        .expect("confirm at git ref");
    assert_eq!(confirmed.state, OperationState::Confirmed);
    assert_eq!(confirmed.publication_state, "not-applicable");
    assert_eq!(
        external.confirmed_head().await.expect("head after confirm"),
        Some("ref-ext-1".to_string())
    );

    let authority_before = external.authority();
    external
        .export_markdown(&base.join("export-e"))
        .expect("export external");
    assert_eq!(external.authority(), authority_before);
    assert_eq!(
        external.confirmed_head().await.expect("head after export"),
        Some("ref-ext-1".to_string())
    );
    let receipt = external
        .receipt(&prepared.idempotency_key)
        .await
        .expect("receipt");
    assert_eq!(receipt.state, OperationState::Confirmed);
    assert_eq!(receipt.confirmed_commit.as_deref(), Some("commit-ext-1"));

    // ServiceManaged: Boards confirms immediately by advancing its
    // durable ref; publishing the export stays a separate step.
    let root_s = base.join("data-s").join("projects").join("svc");
    let service = LocalProject::create(&root_s, params("svc", SourceProfile::ServiceManaged))
        .expect("create service");
    let created = service
        .create_task(NewTask {
            title: "Service task".to_string(),
            ..NewTask::default()
        })
        .await
        .expect("create service task");
    assert_eq!(created.state, OperationState::Confirmed);
    assert_eq!(created.publication_state, "pending");
    assert_eq!(
        service.confirmed_head().await.expect("service head"),
        Some("boards:1".to_string())
    );

    let wrong = service
        .confirm_git_ref(&created.idempotency_key, "commit-x", "ref-x")
        .await
        .expect_err("git confirmation must be refused here");
    assert!(
        matches!(wrong, LocalProjectError::WrongProfile { .. }),
        "got {wrong:?}"
    );

    let authority_before = service.authority();
    service
        .export_markdown(&base.join("export-s"))
        .expect("export service");
    assert_eq!(service.authority(), authority_before);
    assert_eq!(service.authority().profile, SourceProfile::ServiceManaged);
    assert_eq!(
        service.confirmed_head().await.expect("head after export"),
        Some("boards:1".to_string())
    );
    let receipt = service
        .receipt(&created.idempotency_key)
        .await
        .expect("service receipt");
    assert_eq!(receipt.publication_state, "pending");

    let published = service
        .mark_published(&created.idempotency_key)
        .await
        .expect("mark published separately");
    assert_eq!(published.publication_state, "published");
    assert_eq!(service.authority(), authority_before);

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn invalid_inputs_are_typed_and_create_is_not_adoptable() {
    let base = temp_root("invalid");
    let root = base.join("data").join("projects").join("demo");
    let project =
        LocalProject::create(&root, params("demo", SourceProfile::ServiceManaged)).expect("create");

    let missing_dep = project
        .create_task(NewTask {
            title: "Orphan".to_string(),
            dependencies: vec!["TASK-99".to_string()],
            ..NewTask::default()
        })
        .await
        .expect_err("missing dependency must fail");
    assert!(matches!(
        missing_dep,
        LocalProjectError::DependencyNotFound { .. }
    ));

    let empty_title = project
        .create_task(NewTask::default())
        .await
        .expect_err("empty title must fail");
    assert!(matches!(empty_title, LocalProjectError::InvalidInput(_)));

    let editing_missing = project
        .edit_task("TASK-42", TaskEdit::default())
        .await
        .expect_err("editing a missing task must fail");
    assert!(matches!(
        editing_missing,
        LocalProjectError::TaskNotFound { .. }
    ));

    let again = LocalProject::create(&root, params("demo", SourceProfile::ServiceManaged));
    assert!(matches!(
        again,
        Err(LocalProjectError::ProjectExists { .. })
    ));

    let missing = LocalProject::open(base.join("no-such-project"));
    assert!(matches!(
        missing,
        Err(LocalProjectError::ProjectNotFound { .. })
    ));

    let bad_slug = LocalProject::create(
        base.join("data").join("projects").join("backlog"),
        params("backlog", SourceProfile::ServiceManaged),
    );
    assert!(matches!(bad_slug, Err(LocalProjectError::InvalidInput(_))));

    // Duplicate identifiers inside one import source are refused
    // before anything is written.
    let dup_dir = base.join("dup");
    std::fs::create_dir_all(&dup_dir).expect("dup dir");
    let doc = "---\nid: TASK-1\ntitle: One\nstatus: To Do\n---\n\nBody\n";
    std::fs::write(dup_dir.join("a.md"), doc).expect("seed a");
    std::fs::write(dup_dir.join("b.md"), doc).expect("seed b");
    let dup = project
        .import_markdown(&dup_dir)
        .await
        .expect_err("duplicate must fail");
    assert!(matches!(dup, LocalProjectError::DuplicateTaskId { .. }));
    assert!(project.list_tasks().expect("list").is_empty());

    let _ = std::fs::remove_dir_all(&base);
}

#[tokio::test]
async fn reimporting_earlier_bytes_rolls_back_without_duplicates() {
    let base = temp_root("rollback");
    let root = base.join("data").join("projects").join("demo");
    let project = LocalProject::create(&root, params("demo", SourceProfile::ServiceManaged))
        .expect("create project");
    project
        .create_task(NewTask {
            title: "Original title".to_string(),
            notes: Some("original note".to_string()),
            acceptance_criteria: vec![ChecklistEntry::from("original criterion")],
            ..NewTask::default()
        })
        .await
        .expect("create original");

    // Snapshot the original bytes as an earlier export.
    let snapshot = base.join("snapshot");
    let export = project.export_markdown(&snapshot).expect("export snapshot");
    assert_eq!(export.task_ids, vec!["TASK-1".to_string()]);
    let original_bytes =
        std::fs::read_to_string(snapshot.join("tasks").join("task-1.md")).expect("read snapshot");

    // Two edits move the confirmed head past the snapshot twice.
    project
        .edit_task(
            "TASK-1",
            TaskEdit {
                title: Some("Edited title".to_string()),
                ..TaskEdit::default()
            },
        )
        .await
        .expect("first edit");
    project
        .edit_task(
            "TASK-1",
            TaskEdit {
                notes: Some("edited note".to_string()),
                ..TaskEdit::default()
            },
        )
        .await
        .expect("second edit");
    let edited = project
        .get_task("TASK-1")
        .expect("read edited")
        .expect("edited exists");
    assert_eq!(edited.title, "Edited title");
    assert_eq!(edited.notes.as_deref(), Some("edited note"));

    // Reimporting the earlier bytes restores them under the same
    // identifier: no identity collision, no duplicate, same ID.
    let rollback = project
        .import_markdown(&snapshot)
        .await
        .expect("rollback import must not fail with a payload mismatch");
    assert_eq!(rollback.updated, vec!["TASK-1".to_string()]);
    assert!(rollback.created.is_empty());
    assert!(rollback.unchanged.is_empty());
    let restored = project
        .get_task("TASK-1")
        .expect("read restored")
        .expect("restored exists");
    assert_eq!(restored.id, "TASK-1");
    assert_eq!(restored.title, "Original title");
    assert_eq!(restored.notes.as_deref(), Some("original note"));
    assert_eq!(restored.document, original_bytes);
    assert_eq!(project.list_tasks().expect("list").len(), 1);

    // Importing the same bytes once more is a no-op.
    let again = project
        .import_markdown(&snapshot)
        .await
        .expect("second rollback");
    assert_eq!(again.unchanged, vec!["TASK-1".to_string()]);
    assert!(again.created.is_empty() && again.updated.is_empty());

    let _ = std::fs::remove_dir_all(&base);
}
