//! Composition journey (HDB-382): the personal catalog assigns
//! independent `projects/<slug>` folders to two same-named projects
//! of different workspaces, the store keeps each project (task
//! documents, pending journal operations and receipts) in its own
//! folder, and deleting plus rebuilding the catalog loses neither
//! the pending operation nor the receipt.

use std::collections::BTreeMap;
use std::ffi::OsString;

use hodei_boards_backlog::workspace::{resolve_boards_dirs_with, BoardsDirs, LocalCatalog};
use hodei_boards_core::{Project, SourceId, Workspace};
use hodei_boards_store::local_project::{LocalProject, LocalProjectParams, NewTask};
use hodei_boards_store::{OperationState, SourceProfile};

fn hermetic_dirs(base: &std::path::Path) -> BoardsDirs {
    let mut env: BTreeMap<&str, OsString> = BTreeMap::new();
    env.insert("XDG_DATA_HOME", base.join("xdg-data").into_os_string());
    env.insert("XDG_CONFIG_HOME", base.join("xdg-config").into_os_string());
    resolve_boards_dirs_with(move |name| env.get(name).cloned()).expect("resolve hermetic dirs")
}

fn source_hrn(source_id: &str) -> String {
    format!("hrn:hodei:boards:global:acme:BacklogSource/{source_id}")
}

fn make_workspace(path: &str, name: &str) -> Workspace {
    Workspace::new("hodei", "global", "acme", path, name).expect("workspace")
}

fn make_project(path: &str, name: &str, source_id: &str, workspace: &Workspace) -> Project {
    Project::new(
        "hodei",
        "global",
        "acme",
        path,
        name,
        SourceId::new(source_id).expect("source id"),
        Vec::new(),
    )
    .expect("project")
    .with_workspace(workspace)
    .expect("with workspace")
}

fn managed_params(slug: &str, source_id: &str) -> LocalProjectParams {
    LocalProjectParams {
        slug: slug.to_string(),
        source_key: source_hrn(source_id),
        profile: SourceProfile::ExternalRemote,
        ref_name: None,
        task_prefix: None,
        writer_id: "tester".to_string(),
    }
}

#[tokio::test]
async fn catalog_folders_stay_independent_and_pending_and_receipt_survive_rebuild() {
    let base = std::env::temp_dir().join(format!(
        "hdb382-catalog-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let _ = std::fs::remove_dir_all(&base);
    let dirs = hermetic_dirs(&base);

    let ws_a = make_workspace("ws-a", "Alpha");
    let ws_b = make_workspace("ws-b", "Beta");
    let proj_a = make_project("core-a", "Core", "src-a", &ws_a);
    let proj_b = make_project("core-b", "Core", "src-b", &ws_b);
    let workspaces = vec![ws_a.clone(), ws_b.clone()];
    let projects = vec![proj_a.clone(), proj_b.clone()];

    // The catalog assigns both folders before anything exists and
    // creates nothing itself.
    let (mut catalog, report) =
        LocalCatalog::rebuild(&dirs, &workspaces, &projects, &[]).expect("rebuild");
    assert_eq!(report.projects_missing, 2);
    let entry_a = catalog
        .resolve_project(&proj_a.hrn().canonical())
        .expect("entry a");
    let entry_b = catalog
        .resolve_project(&proj_b.hrn().canonical())
        .expect("entry b");
    assert_ne!(entry_a.slug, entry_b.slug);
    let root_a = catalog.project_dir(&dirs, proj_a.hrn()).expect("root a");
    let root_b = catalog.project_dir(&dirs, proj_b.hrn()).expect("root b");
    assert_ne!(root_a, root_b);
    assert!(
        !root_a.exists() && !root_b.exists(),
        "catalog creates no folders"
    );
    catalog.save(&dirs).expect("save catalog");

    // The store creates each same-named project in its own folder.
    // ExternalRemote leaves both creations Prepared (pending).
    let project_a = LocalProject::create(&root_a, managed_params(&entry_a.slug, "src-a"))
        .expect("create project a");
    let created_a = project_a
        .create_task(NewTask {
            title: "Alpha task".to_string(),
            ..NewTask::default()
        })
        .await
        .expect("create task a");
    assert_eq!(created_a.state, OperationState::Prepared);
    drop(project_a);
    let project_b = LocalProject::create(&root_b, managed_params(&entry_b.slug, "src-b"))
        .expect("create project b");
    let created_b = project_b
        .create_task(NewTask {
            title: "Beta task".to_string(),
            ..NewTask::default()
        })
        .await
        .expect("create task b");
    assert_eq!(created_b.state, OperationState::Prepared);
    drop(project_b);

    catalog
        .set_project_alias(proj_a.hrn(), "alpha-core")
        .expect("alias a");
    catalog.save(&dirs).expect("save catalog with alias");

    // Delete the catalog and rebuild: identities, folders and the
    // pending operations survive; only the alias (index data) resets.
    let catalog_path = dirs.catalog_file().expect("catalog path");
    std::fs::remove_file(&catalog_path).expect("delete catalog");
    let (rebuilt, report) =
        LocalCatalog::rebuild(&dirs, &workspaces, &projects, &[]).expect("rebuild after deletion");
    assert_eq!(report.projects_present, 2);
    assert_eq!(
        rebuilt
            .resolve_project(&proj_a.hrn().canonical())
            .expect("entry a recovered")
            .slug,
        entry_a.slug
    );
    assert!(rebuilt.resolve_project("alpha-core").is_none());

    let reopened_a = LocalProject::open(&root_a).expect("reopen a through rebuilt catalog");
    let tasks_a = reopened_a.list_tasks().expect("list a");
    assert_eq!(tasks_a.len(), 1, "folders stayed independent: {tasks_a:?}");
    let pending = reopened_a
        .operation(&created_a.idempotency_key)
        .await
        .expect("operation lookup")
        .expect("pending operation survived catalog deletion");
    assert_eq!(pending.state, OperationState::Prepared);

    reopened_a
        .confirm_git_ref(&created_a.idempotency_key, "commit-ext-1", "ref-ext-1")
        .await
        .expect("confirm a");
    let receipt = reopened_a
        .receipt(&created_a.idempotency_key)
        .await
        .expect("receipt a issued");
    assert_eq!(receipt.idempotency_key, created_a.idempotency_key);
    drop(reopened_a);

    // Rebuild once more from deletion: the receipt and project b's
    // still-pending operation both survive.
    rebuilt.save(&dirs).expect("save rebuilt");
    std::fs::remove_file(&catalog_path).expect("delete catalog again");
    let (rebuilt2, _) =
        LocalCatalog::rebuild(&dirs, &workspaces, &projects, &[]).expect("second rebuild");
    let root_a2 = rebuilt2
        .project_dir(&dirs, proj_a.hrn())
        .expect("root a again");
    assert_eq!(root_a2, root_a);
    let reopened_a2 = LocalProject::open(&root_a2).expect("reopen a again");
    reopened_a2
        .receipt(&created_a.idempotency_key)
        .await
        .expect("receipt survived second rebuild");
    let snapshot = reopened_a2
        .get_task("TASK-1")
        .expect("read task")
        .expect("task exists");
    assert_eq!(snapshot.title, "Alpha task");
    drop(reopened_a2);

    let reopened_b = LocalProject::open(&root_b).expect("reopen b");
    let pending_b = reopened_b
        .operation(&created_b.idempotency_key)
        .await
        .expect("operation lookup b")
        .expect("pending b survived");
    assert_eq!(pending_b.state, OperationState::Prepared);
    assert_eq!(reopened_b.list_tasks().expect("list b").len(), 1);
    drop(reopened_b);

    let _ = std::fs::remove_dir_all(&base);
}
