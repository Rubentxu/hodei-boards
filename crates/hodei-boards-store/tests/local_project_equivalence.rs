//! HDB-168 (S24) characterization: the restart journey and repeated
//! export yield equivalent results, through the public `local_project`
//! API only.
//!
//! 1. Restart: a project created and mutated through the public API
//!    reopens with the same authority, confirmed head, listing order
//!    (numeric task-id order) and full task documents.
//! 2. Repeated export: exporting twice to two targets and once more
//!    over the first target repeats the same report and the same
//!    bytes, every file verbatim against the stored document, and
//!    leaves authority, head and receipt untouched. A target inside
//!    the project root is still refused.
//!
//! This file pins the behavior before `local_project.rs` is split
//! into private `manifest`, `paths`, `storage` and `export` modules;
//! the refactor must keep every assertion here green unchanged.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hodei_boards_store::local_project::{
    ChecklistEntry, LocalProject, LocalProjectParams, NewTask, TaskEdit,
};
use hodei_boards_store::{OperationState, SourceProfile};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_root(tag: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("hdb168-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn params(slug: &str) -> LocalProjectParams {
    LocalProjectParams {
        slug: slug.to_string(),
        source_key: format!("hrn:hodei:boards:global:acme:BacklogSource/local-{slug}"),
        profile: SourceProfile::ServiceManaged,
        ref_name: None,
        task_prefix: None,
        writer_id: "tester".to_string(),
    }
}

fn exported_bytes(dir: &Path, task_ids: &[String]) -> Vec<(String, Vec<u8>)> {
    task_ids
        .iter()
        .map(|id| {
            let bytes = std::fs::read(dir.join("tasks").join(format!("{}.md", id.to_lowercase())))
                .unwrap_or_else(|_| panic!("read exported {id}"));
            (id.clone(), bytes)
        })
        .collect()
}

#[tokio::test]
async fn restart_and_repeated_export_are_equivalent() {
    let base = temp_root("equivalence");
    let root = base.join("data").join("projects").join("demo");

    let project = LocalProject::create(&root, params("demo")).expect("create project");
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
    // Ten tasks in all, so the listing order must stay numeric
    // (TASK-2 before TASK-10) across the restart.
    for number in 2..=10 {
        project
            .create_task(NewTask {
                title: format!("Task number {number}"),
                dependencies: if number == 2 {
                    vec!["TASK-1".to_string()]
                } else {
                    Vec::new()
                },
                ..NewTask::default()
            })
            .await
            .expect("create numbered task");
    }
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

    let authority_before = project.authority();
    let head_before = project.confirmed_head().await.expect("head before restart");
    assert_eq!(head_before.as_deref(), Some("boards:11"));
    let listing_before = project.list_tasks().expect("list before restart");
    let expected_ids: Vec<String> = (1..=10).map(|n| format!("TASK-{n}")).collect();
    assert_eq!(
        listing_before
            .iter()
            .map(|t| t.id.clone())
            .collect::<Vec<_>>(),
        expected_ids
    );
    let snapshots_before: Vec<_> = listing_before
        .iter()
        .map(|summary| {
            project
                .get_task(&summary.id)
                .expect("read before restart")
                .expect("task exists before restart")
        })
        .collect();
    let receipt_before = project
        .receipt(&edited.idempotency_key)
        .await
        .expect("receipt before restart");
    drop(project);

    // Restart: reopening the same root recovers the same answers.
    let reopened = LocalProject::open(&root).expect("reopen after restart");
    assert_eq!(reopened.authority(), authority_before);
    assert_eq!(
        reopened.confirmed_head().await.expect("head after restart"),
        head_before
    );
    assert_eq!(
        reopened.list_tasks().expect("list after restart"),
        listing_before
    );
    let snapshots_after: Vec<_> = listing_before
        .iter()
        .map(|summary| {
            reopened
                .get_task(&summary.id)
                .expect("read after restart")
                .expect("task exists after restart")
        })
        .collect();
    assert_eq!(snapshots_after, snapshots_before);

    // Repeated export: two fresh targets and a repeat over the first
    // one produce equivalent reports and identical bytes, verbatim
    // against the stored documents.
    let first_target = base.join("export-one");
    let second_target = base.join("export-two");
    let export_one = reopened
        .export_markdown(&first_target)
        .expect("first export");
    let export_two = reopened
        .export_markdown(&second_target)
        .expect("second export");
    let export_again = reopened
        .export_markdown(&first_target)
        .expect("repeated export over first target");
    assert_eq!(export_one.task_ids, expected_ids);
    assert_eq!(export_two.task_ids, expected_ids);
    assert_eq!(export_again.task_ids, expected_ids);
    assert_eq!(export_one.directory, first_target);
    assert_eq!(export_two.directory, second_target);
    assert_eq!(export_again.directory, first_target);

    let bytes_one = exported_bytes(&first_target, &expected_ids);
    let bytes_two = exported_bytes(&second_target, &expected_ids);
    assert_eq!(bytes_one, bytes_two);
    for (id, bytes) in &bytes_one {
        let stored = snapshots_before
            .iter()
            .find(|snapshot| &snapshot.id == id)
            .expect("stored snapshot")
            .document
            .as_bytes();
        assert_eq!(bytes.as_slice(), stored, "exported bytes for {id}");
    }

    // Export is an output only: authority, head and the edited
    // operation receipt are exactly as they were before it.
    assert_eq!(reopened.authority(), authority_before);
    assert_eq!(
        reopened.confirmed_head().await.expect("head after exports"),
        head_before
    );
    let receipt_after = reopened
        .receipt(&edited.idempotency_key)
        .await
        .expect("receipt after exports");
    assert_eq!(receipt_after, receipt_before);

    // A target inside the project root stays refused.
    let inside = reopened.export_markdown(&root.join("exports-inside"));
    assert!(
        matches!(
            inside,
            Err(hodei_boards_store::LocalProjectError::InvalidInput(_))
        ),
        "got {inside:?}"
    );

    // A second restart after the exports still recovers the same
    // project, unchanged by them.
    drop(reopened);
    let reopened_again = LocalProject::open(&root).expect("second reopen");
    assert_eq!(reopened_again.authority(), authority_before);
    assert_eq!(
        reopened_again
            .confirmed_head()
            .await
            .expect("head after second restart"),
        head_before
    );
    assert_eq!(
        reopened_again
            .list_tasks()
            .expect("list after second restart"),
        listing_before
    );

    let _ = std::fs::remove_dir_all(&base);
}
