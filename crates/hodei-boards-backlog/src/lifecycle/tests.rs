use super::archive::{archive_draft_with, archive_task_with};
use super::draft::promote_draft_with;
use super::reference_patch::{apply_vacated_cleanup_with, prepare_vacated_cleanup};
use super::restore::restore_task_with;
use super::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Lifecycle Fencing Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

const ARCHIVED_TARGET: &str = "---\nid: TASK-1\ntitle: Target\nstatus: Done\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nTarget.\n";

const ACTIVE_TARGET: &str = "---\nid: TASK-1\ntitle: Target\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nTarget.\n";

const DRAFT: &str = "---\nid: DRAFT-1\ntitle: Draft One\nstatus: Draft\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nDraft one.\n";

fn dependent(id: u32) -> String {
    format!(
            "---\nid: TASK-{id}\ntitle: Dependent {id}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [TASK-1]\n---\n\n## Description\n\nDependent {id}.\n"
        )
}

fn temp_project(tag: &str) -> (PathBuf, ProjectContext) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-lifecycle-fencing-{tag}-{}-{nanos}-{counter}",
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
    let path = root.join(relative);
    fs::write(&path, content).expect("write fixture");
}

/// Reclaims a held lock directory the way a stale-lock writer would: the
/// original directory is captured under a tombstone and a fresh directory
/// (foreign inode) takes its place.
fn replace_lock(lock_dir: &Path) {
    let name = lock_dir
        .file_name()
        .and_then(|value| value.to_str())
        .expect("lock name");
    let tombstone = lock_dir.with_file_name(format!("{name}.foreign"));
    let _ = fs::remove_dir_all(&tombstone);
    fs::rename(lock_dir, &tombstone).expect("capture held lock directory");
    fs::create_dir(lock_dir).expect("create foreign lock directory");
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
fn delete_fails_closed_when_dependent_lock_is_replaced_before_cleanup() {
    let (root, project) = temp_project("delete-held-lock");
    write_fixture(
        &root,
        "backlog/archive/tasks/task-1 - Target.md",
        ARCHIVED_TARGET,
    );
    write_fixture(
        &root,
        "backlog/tasks/task-2 - Dependent 2.md",
        &dependent(2),
    );
    let dependent_path = root.join("backlog/tasks/task-2 - Dependent 2.md");
    let before = fs::read_to_string(&dependent_path).expect("read dependent");
    let lock_path = root.join("backlog/.locks/task-task-2");
    let result = delete_task_with(&project, "1", &|| replace_lock(&lock_path));
    assert!(
        matches!(result, Err(LifecycleError::Lock(_))),
        "delete must fail closed on lost ownership: {result:?}"
    );
    assert_eq!(
        fs::read_to_string(&dependent_path).expect("read dependent"),
        before,
        "dependent must not be rewritten under a foreign lock"
    );
    assert!(
        root.join("backlog/archive/tasks/task-1 - Target.md")
            .is_file(),
        "target must remain the single valid copy"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn delete_reports_applied_cleanup_when_current_lock_is_lost() {
    let (root, project) = temp_project("delete-current-lock");
    write_fixture(
        &root,
        "backlog/archive/tasks/task-1 - Target.md",
        ARCHIVED_TARGET,
    );
    write_fixture(
        &root,
        "backlog/tasks/task-2 - Dependent 2.md",
        &dependent(2),
    );
    let lock_path = root.join("backlog/.locks/task-task-1");
    let result = delete_task_with(&project, "1", &|| replace_lock(&lock_path));
    let Err(LifecycleError::Applied { message }) = result else {
        panic!("delete must fail closed after losing its own lock: {result:?}");
    };
    assert!(
        message.contains("references were already removed from TASK-2"),
        "{message}"
    );
    assert!(
        root.join("backlog/archive/tasks/task-1 - Target.md")
            .is_file(),
        "target must not be removed under a foreign lock"
    );
    let dependent = fs::read_to_string(root.join("backlog/tasks/task-2 - Dependent 2.md"))
        .expect("read dependent");
    assert!(!dependent.contains("TASK-1"), "{dependent}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cleanup_rewrites_fail_closed_when_later_lock_is_replaced_mid_cleanup() {
    let (root, project) = temp_project("cleanup-mid-lock");
    write_fixture(
        &root,
        "backlog/archive/tasks/task-1 - Target.md",
        ARCHIVED_TARGET,
    );
    write_fixture(
        &root,
        "backlog/tasks/task-2 - Dependent 2.md",
        &dependent(2),
    );
    write_fixture(
        &root,
        "backlog/tasks/task-3 - Dependent 3.md",
        &dependent(3),
    );
    let held = prepare_vacated_cleanup(&project, "TASK-1", "task").expect("hold locks");
    let third_path = root.join("backlog/tasks/task-3 - Dependent 3.md");
    let third_before = fs::read_to_string(&third_path).expect("read TASK-3");
    let third_lock = root.join("backlog/.locks/task-task-3");
    let result = apply_vacated_cleanup_with(&project, &held, "TASK-1", "task", &|cleaned| {
        if cleaned == "TASK-2" {
            replace_lock(&third_lock);
        }
    });
    let Err(LifecycleError::Applied { message }) = result else {
        panic!("cleanup must fail closed when a retained lock is lost: {result:?}");
    };
    assert!(
        message.contains("references were already removed from TASK-2"),
        "{message}"
    );
    assert_eq!(
        fs::read_to_string(&third_path).expect("read TASK-3"),
        third_before,
        "the later dependent must not be rewritten under a foreign lock"
    );
    let cleaned = fs::read_to_string(root.join("backlog/tasks/task-2 - Dependent 2.md"))
        .expect("read TASK-2");
    assert!(!cleaned.contains("TASK-1"), "{cleaned}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn demote_fails_closed_and_removes_draft_when_create_lock_is_replaced() {
    let (root, project) = temp_project("demote-create-lock");
    write_fixture(&root, "backlog/tasks/task-1 - Target.md", ACTIVE_TARGET);
    let task_path = root.join("backlog/tasks/task-1 - Target.md");
    let before = fs::read_to_string(&task_path).expect("read task");
    let create_lock = root.join("backlog/.locks/create");
    let result = demote_task_with(&project, "1", &|| replace_lock(&create_lock), false);
    assert!(
        matches!(
            result,
            Err(LifecycleError::Lock(_)) | Err(LifecycleError::Mutation(MutationError::Lock(_)))
        ),
        "demote must fail closed on a lost create lock: {result:?}"
    );
    assert_eq!(
        fs::read_to_string(&task_path).expect("read task"),
        before,
        "the original task must remain untouched"
    );
    assert!(
        markdown_files(&root.join("backlog/drafts")).is_empty(),
        "no draft with a duplicate ID may remain"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn promote_fails_closed_and_removes_task_copy_when_create_lock_is_replaced() {
    let (root, project) = temp_project("promote-create-lock");
    write_fixture(&root, "backlog/drafts/draft-1 - Draft One.md", DRAFT);
    let draft_path = root.join("backlog/drafts/draft-1 - Draft One.md");
    let before = fs::read_to_string(&draft_path).expect("read draft");
    let create_lock = root.join("backlog/.locks/create");
    let result = promote_draft_with(&project, "1", &|| replace_lock(&create_lock));
    assert!(
        matches!(
            result,
            Err(LifecycleError::Lock(_)) | Err(LifecycleError::Mutation(MutationError::Lock(_)))
        ),
        "promote must fail closed on a lost create lock: {result:?}"
    );
    assert_eq!(
        fs::read_to_string(&draft_path).expect("read draft"),
        before,
        "the draft must remain the single valid copy"
    );
    assert!(
        markdown_files(&root.join("backlog/tasks")).is_empty(),
        "no task with a duplicate ID may remain"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn archive_draft_fails_closed_without_moving_when_lock_is_replaced() {
    let (root, project) = temp_project("archive-draft-lock");
    write_fixture(&root, "backlog/drafts/draft-1 - Draft One.md", DRAFT);
    let lock_path = root.join("backlog/.locks/draft-draft-1");
    let result = archive_draft_with(&project, "1", &|| replace_lock(&lock_path));
    assert!(
        matches!(result, Err(LifecycleError::Lock(_))),
        "archive draft must fail closed on a lost lock: {result:?}"
    );
    assert!(root.join("backlog/drafts/draft-1 - Draft One.md").is_file());
    assert!(!root
        .join("backlog/archive/drafts/draft-1 - Draft One.md")
        .exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn archive_task_fails_closed_without_moving_when_create_lock_is_replaced() {
    let (root, project) = temp_project("archive-task-lock");
    write_fixture(&root, "backlog/tasks/task-1 - Target.md", ACTIVE_TARGET);
    let create_lock = root.join("backlog/.locks/create");
    let result = archive_task_with(&project, "1", &|| replace_lock(&create_lock));
    assert!(
        matches!(result, Err(LifecycleError::Lock(_))),
        "archive task must fail closed on a lost lock: {result:?}"
    );
    assert!(root.join("backlog/tasks/task-1 - Target.md").is_file());
    assert!(!root
        .join("backlog/archive/tasks/task-1 - Target.md")
        .exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn restore_task_fails_closed_without_moving_when_task_lock_is_replaced() {
    let (root, project) = temp_project("restore-task-lock");
    write_fixture(
        &root,
        "backlog/archive/tasks/task-1 - Target.md",
        ARCHIVED_TARGET,
    );
    let lock_path = root.join("backlog/.locks/task-task-1");
    let result = restore_task_with(&project, "1", &|| replace_lock(&lock_path));
    assert!(
        matches!(result, Err(LifecycleError::Lock(_))),
        "restore task must fail closed on a lost lock: {result:?}"
    );
    assert!(root
        .join("backlog/archive/tasks/task-1 - Target.md")
        .is_file());
    assert!(!root.join("backlog/tasks/task-1 - Target.md").exists());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn move_and_verify_owner_rolls_back_when_ownership_is_lost_after_move() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let root = std::env::temp_dir().join(format!(
        "hodei-lifecycle-fencing-move-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&root).expect("create temp root");
    let from = root.join("from.md");
    let to = root.join("to.md");
    fs::write(&from, "record-bytes").expect("write source");
    let verify_owner = || {
        Err(LifecycleError::Lock(LockError::Create(
                "The create lock was lost before the task file could be written; retry when appropriate."
                    .to_string(),
            )))
    };
    let result = move_and_verify_owner(&from, &to, &verify_owner);
    assert!(
        matches!(result, Err(LifecycleError::Lock(_))),
        "moved record must fail closed when ownership is lost: {result:?}"
    );
    assert!(
        from.is_file(),
        "the moved record must be restored to its source"
    );
    assert!(!to.exists(), "no record may remain at the destination");
    assert_eq!(
        fs::read_to_string(&from).expect("read source"),
        "record-bytes"
    );
    let _ = fs::remove_dir_all(&root);
}
