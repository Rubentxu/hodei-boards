//! Composition journey (HDB-70 / DIST-LOC1): the managed local
//! project root comes from the per-user XDG data home
//! (`BoardsDirs::managed_project_path`, DIST-CTX2), the store keeps
//! the project there, and the exported Markdown still parses under
//! the Backlog.md profile of the backlog crate.

use std::collections::BTreeMap;
use std::ffi::OsString;

use hodei_boards_backlog::task::parse_task;
use hodei_boards_backlog::workspace::resolve_boards_dirs_with;
use hodei_boards_store::local_project::{
    ChecklistEntry, LocalProject, LocalProjectParams, NewTask, TaskEdit,
};
use hodei_boards_store::SourceProfile;

fn hermetic_dirs(data_home: &std::path::Path) -> hodei_boards_backlog::workspace::BoardsDirs {
    let mut env: BTreeMap<&str, OsString> = BTreeMap::new();
    env.insert("XDG_DATA_HOME", data_home.to_path_buf().into_os_string());
    resolve_boards_dirs_with(move |name| env.get(name).cloned()).expect("resolve hermetic dirs")
}

#[tokio::test]
async fn managed_project_composes_xdg_data_home_store_and_markdown_profile() {
    let base = std::env::temp_dir().join(format!(
        "hdb70-compose-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let _ = std::fs::remove_dir_all(&base);
    let data_home = base.join("xdg-data");
    let repo = base.join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");

    let dirs = hermetic_dirs(&data_home);
    let root = dirs
        .managed_project_path("demo")
        .expect("managed project path");
    assert!(
        root.starts_with(&data_home),
        "root {root:?} outside data home"
    );

    let project = LocalProject::create(
        &root,
        LocalProjectParams {
            slug: "demo".to_string(),
            source_key: "hrn:hodei:boards:global:acme:BacklogSource/local-demo".to_string(),
            profile: SourceProfile::ServiceManaged,
            ref_name: None,
            task_prefix: None,
            writer_id: "tester".to_string(),
        },
    )
    .expect("create managed project");
    project
        .create_task(NewTask {
            title: "Base".to_string(),
            acceptance_criteria: vec![ChecklistEntry::from("base works")],
            ..NewTask::default()
        })
        .await
        .expect("create base");
    project
        .create_task(NewTask {
            title: "Follow-up".to_string(),
            description: Some("Does the follow-up".to_string()),
            notes: Some("a working note".to_string()),
            dependencies: vec!["TASK-1".to_string()],
            ..NewTask::default()
        })
        .await
        .expect("create follow-up");
    project
        .edit_task(
            "TASK-2",
            TaskEdit {
                acceptance_criteria: Some(vec![ChecklistEntry::new("follow-up works", true)]),
                ..TaskEdit::default()
            },
        )
        .await
        .expect("edit follow-up");
    drop(project);

    // Restart through the same composed root.
    let reopened = LocalProject::open(&root).expect("reopen managed project");
    let snapshot = reopened
        .get_task("TASK-2")
        .expect("read follow-up")
        .expect("follow-up exists");
    assert_eq!(snapshot.notes.as_deref(), Some("a working note"));

    // The stored Markdown parses under the Backlog.md profile with
    // dependencies, criteria and notes recovered by that parser.
    let stored =
        std::fs::read_to_string(root.join("tasks").join("task-2.md")).expect("read stored doc");
    let parsed = parse_task(&stored, None).expect("parse under Backlog.md profile");
    assert_eq!(parsed.id, "TASK-2");
    assert_eq!(parsed.title, "Follow-up");
    assert_eq!(parsed.dependencies, vec!["TASK-1".to_string()]);
    assert_eq!(parsed.description, "Does the follow-up");
    assert_eq!(
        parsed.implementation_notes.as_deref(),
        Some("a working note")
    );
    assert_eq!(parsed.acceptance_criteria_items.len(), 1);
    assert_eq!(parsed.acceptance_criteria_items[0].text, "follow-up works");
    assert!(parsed.acceptance_criteria_items[0].checked);

    // Export through the composed surface and parse the export too.
    let export_dir = base.join("exported");
    reopened.export_markdown(&export_dir).expect("export");
    let exported =
        std::fs::read_to_string(export_dir.join("tasks").join("task-2.md")).expect("read export");
    let reparsed = parse_task(&exported, None).expect("parse exported doc");
    assert_eq!(reparsed.dependencies, vec!["TASK-1".to_string()]);

    // The repository directory stayed untouched throughout.
    let repo_entries: Vec<_> = std::fs::read_dir(&repo).expect("repo entries").collect();
    assert!(repo_entries.is_empty());

    let _ = std::fs::remove_dir_all(&base);
}
