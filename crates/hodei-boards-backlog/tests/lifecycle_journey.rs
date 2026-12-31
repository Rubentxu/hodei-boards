//! HDB-172 (S29) characterization of the lifecycle surface: the demote
//! journey (task vacates its ID, links are cleaned everywhere) and the
//! archive/restore journey (bytes preserved apart from the lifecycle
//! stamp lines recording each move, links preserved), through the
//! public API only. This file pins, before `lifecycle.rs` is split into
//! private submodules (archive, restore, draft, reference_patch with the
//! coordination kept in the facade), the visible outcomes, the cleaned
//! reporting order, the filesystem effects and the refusal errors. The
//! refactor must keep every assertion here green unchanged.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::lifecycle::{
    archive_task, demote_task, demote_task_as_draft, find_task, healthy_drafts, promote_draft,
    restore_task, LifecycleError,
};
use hodei_boards_backlog::project::ProjectContext;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Lifecycle Journey Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

const TARGET: &str = "---\nid: TASK-1\ntitle: Target\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-2]\nreferences: [TASK-1, TASK-2]\n---\n\n## Description\n\nTarget.\n";

const DEPENDENT: &str = "---\nid: TASK-2\ntitle: Dependent\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-1]\n---\n\n## Description\n\nDependent.\n";

const REFERENCER: &str = "---\nid: TASK-3\ntitle: Referencer\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nreferences: [TASK-1]\n---\n\n## Description\n\nReferencer.\n";

const LINKED_DRAFT: &str = "---\nid: DRAFT-1\ntitle: Linked Draft\nstatus: Draft\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-1]\n---\n\n## Description\n\nLinked draft.\n";

fn temp_project(tag: &str) -> (PathBuf, ProjectContext) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-lifecycle-journey-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/drafts",
        "backlog/archive/tasks",
        "backlog/archive/drafts",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    let project = ProjectContext::open(&root).expect("open project");
    (root, project)
}

fn write_fixture(root: &Path, relative: &str, content: &str) {
    fs::write(root.join(relative), content).expect("write fixture");
}

fn markdown_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read dir")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "md"))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn demote_cleans_task_and_draft_links_then_promote_restores_record() {
    let (root, project) = temp_project("demote-promote");
    write_fixture(&root, "backlog/tasks/task-1 - Target.md", TARGET);
    write_fixture(&root, "backlog/tasks/task-2 - Dependent.md", DEPENDENT);
    write_fixture(&root, "backlog/tasks/task-3 - Referencer.md", REFERENCER);
    write_fixture(
        &root,
        "backlog/drafts/draft-1 - Linked Draft.md",
        LINKED_DRAFT,
    );

    let outcome = demote_task(&project, "1").expect("demote TASK-1");
    assert_eq!(outcome.task_id, "TASK-1");
    assert_eq!(outcome.cleaned_task_ids, ["TASK-2", "TASK-3", "DRAFT-1"]);

    // The vacated task ID is gone and the record now lives as DRAFT-2,
    // keeping its links to other records but not to the vacated ID.
    assert!(
        matches!(
            find_task(&project, "1"),
            Err(LifecycleError::TaskNotFound { .. })
        ),
        "vacated TASK-1 must not resolve after demotion"
    );
    assert_eq!(
        markdown_files(&root.join("backlog/tasks")),
        ["task-2 - Dependent.md", "task-3 - Referencer.md"]
    );
    let drafts = healthy_drafts(&project).expect("list healthy drafts");
    let demoted = drafts
        .iter()
        .find(|(_, id, _)| id == "DRAFT-2")
        .expect("demoted record is DRAFT-2");
    assert_eq!(demoted.2.title, "Target");
    assert_eq!(demoted.2.dependencies, ["TASK-2"]);
    assert_eq!(demoted.2.references, ["TASK-2"]);

    // Dependencies, references and draft dependencies naming TASK-1 were
    // removed and stay removed; nothing else changed about those records.
    let dependent = find_task(&project, "2").expect("find TASK-2");
    assert!(dependent.dependencies.is_empty(), "{dependent:?}");
    let referencer = find_task(&project, "3").expect("find TASK-3");
    assert!(referencer.references.is_empty(), "{referencer:?}");
    let linked_draft = drafts
        .iter()
        .find(|(_, id, _)| id == "DRAFT-1")
        .expect("pre-existing draft survives");
    assert!(linked_draft.2.dependencies.is_empty(), "{linked_draft:?}");

    // Repeating the demotion refuses: the ID no longer names a task.
    assert!(matches!(
        demote_task(&project, "1"),
        Err(LifecycleError::TaskNotFound { .. })
    ));

    // Promoting the draft back restores the record as the next task ID,
    // without resurrecting the cleaned links.
    let promoted = promote_draft(&project, "2").expect("promote DRAFT-2");
    assert_eq!(promoted.id, "TASK-4");
    assert_eq!(promoted.title, "Target");
    assert_eq!(promoted.status, "To Do");
    assert!(!promoted.archived);
    assert_eq!(promoted.dependencies, ["TASK-2"]);
    assert_eq!(
        promoted.file_path.as_deref(),
        Some(root.join("backlog/tasks/task-4 - Target.md").as_path())
    );
    // The cleaned draft was rewritten under its sanitized file name.
    assert_eq!(
        markdown_files(&root.join("backlog/drafts")),
        ["draft-1 - Linked-Draft.md"]
    );
    let dependent = find_task(&project, "2").expect("find TASK-2 after promote");
    assert!(dependent.dependencies.is_empty(), "{dependent:?}");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn demote_as_draft_marks_draft_status_and_cleans_links() {
    let (root, project) = temp_project("demote-as-draft");
    write_fixture(&root, "backlog/tasks/task-1 - Target.md", TARGET);
    write_fixture(&root, "backlog/tasks/task-2 - Dependent.md", DEPENDENT);

    let outcome = demote_task_as_draft(&project, "1").expect("demote TASK-1 as draft");
    assert_eq!(outcome.task_id, "TASK-1");
    assert_eq!(outcome.cleaned_task_ids, ["TASK-2"]);

    let drafts = healthy_drafts(&project).expect("list healthy drafts");
    let demoted = drafts
        .iter()
        .find(|(_, id, _)| id == "DRAFT-1")
        .expect("demoted record is DRAFT-1");
    assert_eq!(demoted.2.status, "Draft");
    assert!(demoted.2.updated_date.is_some(), "{demoted:?}");
    assert_eq!(demoted.2.references, ["TASK-2"]);
    let dependent = find_task(&project, "2").expect("find TASK-2");
    assert!(dependent.dependencies.is_empty(), "{dependent:?}");

    let _ = fs::remove_dir_all(&root);
}

fn without_lifecycle_stamp_lines(content: &str) -> String {
    content
        .lines()
        .filter(|line| {
            !line.starts_with("archived_at:")
                && !line.starts_with("archived_at_origin:")
                && !line.starts_with("restored_at:")
                && !line.starts_with("restored_at_origin:")
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

#[test]
fn archive_then_restore_preserves_bytes_and_links() {
    let (root, project) = temp_project("archive-restore");
    write_fixture(&root, "backlog/tasks/task-1 - Target.md", TARGET);
    write_fixture(&root, "backlog/tasks/task-2 - Dependent.md", DEPENDENT);
    let active_path = root.join("backlog/tasks/task-1 - Target.md");
    let archived_path = root.join("backlog/archive/tasks/task-1 - Target.md");

    let archived = archive_task(&project, "1").expect("archive TASK-1");
    assert!(archived.archived);
    assert_eq!(archived.file_path.as_deref(), Some(archived_path.as_path()));
    assert!(!active_path.exists());
    let archived_bytes = fs::read_to_string(&archived_path).expect("read archived");
    assert_eq!(
        without_lifecycle_stamp_lines(&archived_bytes),
        TARGET,
        "archive adds only its lifecycle stamp lines to the moved bytes"
    );
    assert!(archived.archived_at.is_some(), "{archived:?}");

    // Archiving archives nothing else: links to the ID stay untouched.
    let dependent = find_task(&project, "2").expect("find TASK-2");
    assert_eq!(dependent.dependencies, ["TASK-1"]);

    // Repeating each move refuses with the typed lifecycle errors.
    assert!(matches!(
        archive_task(&project, "1"),
        Err(LifecycleError::ArchivedReadOnly { id }) if id == "TASK-1"
    ));

    let restored = restore_task(&project, "1").expect("restore TASK-1");
    assert!(!restored.archived);
    assert_eq!(restored.file_path.as_deref(), Some(active_path.as_path()));
    assert!(!archived_path.exists());
    let restored_bytes = fs::read_to_string(&active_path).expect("read restored");
    assert_eq!(
        without_lifecycle_stamp_lines(&restored_bytes),
        TARGET,
        "restore adds only its lifecycle stamp lines to the moved bytes"
    );
    assert!(restored.restored_at.is_some(), "{restored:?}");
    let dependent = find_task(&project, "2").expect("find TASK-2 after restore");
    assert_eq!(dependent.dependencies, ["TASK-1"]);

    assert!(matches!(
        restore_task(&project, "1"),
        Err(LifecycleError::NotArchived { id, operation })
            if id == "TASK-1" && operation == "restore"
    ));

    let _ = fs::remove_dir_all(&root);
}
