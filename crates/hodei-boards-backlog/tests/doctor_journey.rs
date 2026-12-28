//! HDB-176 (S34) characterization of the doctor surface: the diagnostic
//! traversal repeated without writes and the explicit repair repeated
//! with equivalent results, through the public API only. This file pins,
//! before `doctor.rs` is split into private submodules (diagnose,
//! repair, cleanup with the coordination kept in the facade), the
//! visible findings, the repair plan, the filesystem effects and the
//! refusal to write without an explicit action. The refactor must keep
//! every assertion here green unchanged.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::doctor::{
    diagnose, preview_repair, select_cleanup_candidates, ArchivedTaskMove, CleanupRequest,
    DoctorHandlers, DuplicateIdGroup, DuplicateRepairChange, ReferenceReview,
};
use hodei_boards_backlog::project::ProjectContext;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Doctor Journey Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

const FIRST: &str = "---\nid: TASK-1\ntitle: First\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nFirst body.\n";

const SECOND: &str = "---\nid: TASK-1\ntitle: Second\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-02T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nSecond body.\n";

const RENAMED_SECOND: &str = "---\nid: TASK-5\ntitle: Second\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-02T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nSecond body.\n";

const INDEPENDENT: &str = "---\nid: TASK-4\ntitle: Independent\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-03T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nIndependent body mentions TASK-1.\n";

const ARCHIVED: &str = "---\nid: TASK-2\ntitle: Archived\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-04T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nArchived body.\n";

const OLD_DONE: &str = "---\nid: TASK-1\ntitle: Old Done\nstatus: Done\nassignee: []\ncreated_date: '2020-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nOld done.\n";

const LISTED_DONE: &str = "---\nid: TASK-2\ntitle: Listed Done\nstatus: Done\nassignee: []\ncreated_date: '2020-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nListed done.\n";

const OPEN: &str = "---\nid: TASK-3\ntitle: Open\nstatus: To Do\nassignee: []\ncreated_date: '2020-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nOpen.\n";

fn temp_project(tag: &str) -> (PathBuf, ProjectContext) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-doctor-journey-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/docs",
        "backlog/decisions",
        "backlog/drafts",
        "backlog/archive/tasks",
        "backlog/completed",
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

fn write_corpus(root: &Path) {
    write_fixture(root, "backlog/tasks/task-1 - First.md", FIRST);
    write_fixture(root, "backlog/tasks/task-1 - Second.md", SECOND);
    write_fixture(root, "backlog/tasks/task-4 - Independent.md", INDEPENDENT);
    write_fixture(root, "backlog/completed/task-2 - Archived.md", ARCHIVED);
}

fn tree(root: &Path) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        let Ok(read) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .expect("relative path")
                    .to_string_lossy()
                    .replace('\\', "/");
                let bytes = fs::read(&path).expect("read file");
                entries.push((relative, String::from_utf8_lossy(&bytes).to_string()));
            }
        }
    }
    entries.sort();
    entries
}

fn expected_report() -> hodei_boards_backlog::doctor::DoctorReport {
    hodei_boards_backlog::doctor::DoctorReport {
        duplicate_tasks: vec![DuplicateIdGroup {
            id: "TASK-1".to_string(),
            paths: vec![
                "backlog/tasks/task-1 - First.md".to_string(),
                "backlog/tasks/task-1 - Second.md".to_string(),
            ],
        }],
        archived_outside: vec![ArchivedTaskMove {
            source_path: "backlog/completed/task-2 - Archived.md".to_string(),
            target_path: "backlog/archive/tasks/task-2 - Archived.md".to_string(),
        }],
        ..hodei_boards_backlog::doctor::DoctorReport::default()
    }
}

fn expected_references() -> Vec<ReferenceReview> {
    vec![ReferenceReview {
        path: "backlog/tasks/task-4 - Independent.md".to_string(),
        line: 13,
        text: "Independent body mentions TASK-1.".to_string(),
        ids: vec!["TASK-1".to_string()],
    }]
}

#[test]
fn doctor_diagnose_and_preview_repeat_without_writes() {
    let (root, project) = temp_project("diagnose-repeat");
    write_corpus(&root);
    let handlers = DoctorHandlers::new(project.clone());
    let before = tree(&root);

    // The diagnostic traversal is repeatable: two runs report the same
    // findings and the free function agrees with the handler facade.
    let first_report = handlers.diagnose().expect("diagnose");
    assert_eq!(first_report, expected_report());
    assert!(first_report.has_findings());
    assert!(first_report.has_archived_outside());
    assert_eq!(tree(&root), before, "diagnose writes nothing");
    let second_report = handlers.diagnose().expect("diagnose again");
    assert_eq!(second_report, first_report);
    assert_eq!(tree(&root), before, "a repeated diagnose writes nothing");
    assert_eq!(
        diagnose(&project).expect("diagnose free function"),
        first_report
    );
    assert_eq!(tree(&root), before, "the free diagnose writes nothing");

    // The preview is part of the diagnostic path: it names the rename
    // and the archived move, twice with the same plan and fingerprint,
    // and still writes nothing.
    let first_plan = handlers.preview_repair().expect("preview");
    assert!(first_plan.repairable(), "{first_plan:?}");
    assert_eq!(
        first_plan.changes,
        vec![DuplicateRepairChange {
            source_path: "backlog/tasks/task-1 - Second.md".to_string(),
            target_path: "backlog/tasks/task-5 - Second.md".to_string(),
            old_id: "TASK-1".to_string(),
            new_id: "TASK-5".to_string(),
        }]
    );
    assert_eq!(
        first_plan.archived_moves,
        expected_report().archived_outside
    );
    assert_eq!(first_plan.references, expected_references());
    assert!(first_plan.blocked_reasons.is_empty());
    assert!(!first_plan.fingerprint.is_empty());
    assert_eq!(
        first_plan
            .source_digests
            .iter()
            .map(|(path, _)| path.clone())
            .collect::<Vec<String>>(),
        vec![
            "backlog/tasks/task-1 - Second.md".to_string(),
            "backlog/completed/task-2 - Archived.md".to_string(),
        ]
    );
    assert_eq!(tree(&root), before, "preview writes nothing");
    let second_plan = handlers.preview_repair().expect("preview again");
    assert_eq!(second_plan, first_plan);
    assert_eq!(second_plan.fingerprint, first_plan.fingerprint);
    assert_eq!(tree(&root), before, "a repeated preview writes nothing");
    assert_eq!(
        preview_repair(&project).expect("preview free function"),
        first_plan
    );
    assert_eq!(tree(&root), before, "the free preview writes nothing");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn doctor_explicit_repair_applies_once_and_repeat_is_equivalent_noop() {
    let (root, project) = temp_project("repair-repeat");
    write_corpus(&root);
    let handlers = DoctorHandlers::new(project.clone());
    let before = tree(&root);

    // Only the explicit application writes: it renames the duplicate
    // under its own identity, moves the legacy archived record keeping
    // its bytes, and leaves every unnamed record untouched.
    let plan = handlers.preview_repair().expect("preview");
    assert_eq!(tree(&root), before, "preview writes nothing");
    let outcome = handlers.apply_repair(&plan).expect("apply repair");
    assert_eq!(outcome.repaired, plan.changes);
    assert_eq!(outcome.moved, plan.archived_moves);
    assert!(outcome.failures.is_empty());
    assert_eq!(outcome.blocked_reasons, plan.blocked_reasons);

    assert_eq!(
        fs::read_to_string(root.join("backlog/tasks/task-1 - First.md")).expect("read first"),
        FIRST
    );
    assert!(!root.join("backlog/tasks/task-1 - Second.md").exists());
    assert_eq!(
        fs::read_to_string(root.join("backlog/tasks/task-5 - Second.md")).expect("read renamed"),
        RENAMED_SECOND,
        "only the frontmatter identity changed"
    );
    assert_eq!(
        fs::read_to_string(root.join("backlog/tasks/task-4 - Independent.md"))
            .expect("read independent"),
        INDEPENDENT,
        "a record the preview did not name keeps its bytes"
    );
    assert!(!root.join("backlog/completed/task-2 - Archived.md").exists());
    assert_eq!(
        fs::read_to_string(root.join("backlog/archive/tasks/task-2 - Archived.md"))
            .expect("read moved"),
        ARCHIVED,
        "the moved record keeps its bytes and its identity"
    );

    // After the repair the corpus diagnoses clean, twice.
    let clean = handlers.diagnose().expect("diagnose after repair");
    assert_eq!(clean, hodei_boards_backlog::doctor::DoctorReport::default());
    assert!(!clean.has_findings());
    assert!(!clean.has_archived_outside());
    assert_eq!(handlers.diagnose().expect("diagnose again"), clean);

    // Repeating the explicit repair journey (fresh preview, fresh
    // application) is an equivalent no-op: empty plan, empty outcome,
    // and the corpus does not change.
    let repaired_tree = tree(&root);
    let second_plan = handlers.preview_repair().expect("preview after repair");
    assert!(second_plan.repairable(), "{second_plan:?}");
    assert!(second_plan.changes.is_empty());
    assert!(second_plan.archived_moves.is_empty());
    assert!(second_plan.references.is_empty());
    assert!(second_plan.blocked_reasons.is_empty());
    assert!(second_plan.source_digests.is_empty());
    assert_eq!(
        handlers.preview_repair().expect("preview again"),
        second_plan
    );
    assert_eq!(tree(&root), repaired_tree, "previews write nothing");
    let second_outcome = handlers
        .apply_repair(&second_plan)
        .expect("apply empty repair");
    assert!(second_outcome.repaired.is_empty());
    assert!(second_outcome.moved.is_empty());
    assert!(second_outcome.failures.is_empty());
    assert!(second_outcome.blocked_reasons.is_empty());
    assert_eq!(
        tree(&root),
        repaired_tree,
        "the repeated repair writes nothing new"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn doctor_cleanup_requires_confirmation_and_repeat_is_noop() {
    let (root, project) = temp_project("cleanup-repeat");
    write_fixture(&root, "backlog/tasks/task-1 - Old Done.md", OLD_DONE);
    write_fixture(&root, "backlog/tasks/task-2 - Listed Done.md", LISTED_DONE);
    write_fixture(&root, "backlog/tasks/task-3 - Open.md", OPEN);
    let handlers = DoctorHandlers::new(project.clone());
    let before = tree(&root);

    // Selection is diagnostic: repeating it agrees (handler and free
    // function) and writes nothing.
    let selected = handlers.select_cleanup_candidates(0).expect("select");
    assert_eq!(selected, vec!["TASK-1".to_string(), "TASK-2".to_string()]);
    assert_eq!(
        handlers.select_cleanup_candidates(0).expect("select again"),
        selected
    );
    let free_selected: Vec<String> = select_cleanup_candidates(&project, 0)
        .expect("select free function")
        .into_iter()
        .map(|task| task.id)
        .collect();
    assert_eq!(free_selected, selected);
    assert_eq!(tree(&root), before, "selection writes nothing");

    // Without confirmation, and with a dry run, cleanup archives
    // nothing; only the explicit confirmed run writes.
    let unconfirmed = handlers
        .cleanup(CleanupRequest {
            age_days: 0,
            confirmed: false,
            dry_run: false,
        })
        .expect("unconfirmed cleanup");
    assert!(unconfirmed.cancelled);
    assert_eq!(unconfirmed.candidates, selected);
    assert!(unconfirmed.archived.is_empty());
    assert!(unconfirmed.skipped.is_empty());
    assert!(unconfirmed.failed.is_empty());
    assert_eq!(tree(&root), before, "an unconfirmed cleanup writes nothing");

    let dry_run = handlers
        .cleanup(CleanupRequest {
            age_days: 0,
            confirmed: true,
            dry_run: true,
        })
        .expect("dry run cleanup");
    assert!(!dry_run.cancelled);
    assert_eq!(dry_run.candidates, selected);
    assert!(dry_run.archived.is_empty());
    assert_eq!(tree(&root), before, "a dry run writes nothing");

    let confirmed = handlers
        .cleanup(CleanupRequest {
            age_days: 0,
            confirmed: true,
            dry_run: false,
        })
        .expect("confirmed cleanup");
    assert!(!confirmed.cancelled);
    assert_eq!(confirmed.candidates, selected);
    assert_eq!(confirmed.archived, selected);
    assert!(confirmed.skipped.is_empty());
    assert!(confirmed.failed.is_empty());
    assert!(!root.join("backlog/tasks/task-1 - Old Done.md").exists());
    assert_eq!(
        fs::read_to_string(root.join("backlog/archive/tasks/task-1 - Old Done.md"))
            .expect("read archived"),
        OLD_DONE,
        "cleanup archives without rewriting bytes"
    );
    assert_eq!(
        fs::read_to_string(root.join("backlog/tasks/task-3 - Open.md")).expect("read open"),
        OPEN,
        "a record outside the selection keeps its bytes"
    );

    // Repeating the confirmed cleanup is an equivalent no-op.
    let cleaned_tree = tree(&root);
    let repeated = handlers
        .cleanup(CleanupRequest {
            age_days: 0,
            confirmed: true,
            dry_run: false,
        })
        .expect("repeated cleanup");
    assert!(!repeated.cancelled);
    assert!(repeated.candidates.is_empty());
    assert!(repeated.archived.is_empty());
    assert_eq!(
        tree(&root),
        cleaned_tree,
        "the repeated cleanup writes nothing new"
    );

    // The explicit-list archive keeps the same discipline: records that
    // left the board or the terminal status are skipped, in order, and
    // repeating the call reports the same outcome without writing.
    let listed = handlers
        .archive_terminal_tasks(&["TASK-1".to_string(), "TASK-3".to_string()])
        .expect("archive listed");
    assert_eq!(
        listed.candidates,
        vec!["TASK-1".to_string(), "TASK-3".to_string()]
    );
    assert!(listed.archived.is_empty());
    assert_eq!(
        listed.skipped,
        vec![
            (
                "TASK-1".to_string(),
                "it is no longer on the board".to_string()
            ),
            ("TASK-3".to_string(), "its status is now To Do".to_string()),
        ]
    );
    assert!(listed.failed.is_empty());
    assert_eq!(tree(&root), cleaned_tree);
    let listed_again = handlers
        .archive_terminal_tasks(&["TASK-1".to_string(), "TASK-3".to_string()])
        .expect("archive listed again");
    assert_eq!(listed_again, listed);
    assert_eq!(
        tree(&root),
        cleaned_tree,
        "the repeated listed archive writes nothing new"
    );

    let _ = fs::remove_dir_all(&root);
}
