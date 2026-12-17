//! Integration tests for the corpus doctor: diagnosis, repair and cleanup.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::doctor::{CleanupRequest, DoctorHandlers};
use hodei_boards_backlog::project::ProjectContext;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Doctor Fixture\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/msedit'\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

struct TempProject {
    path: PathBuf,
}

impl TempProject {
    fn new(label: &str) -> Self {
        Self::build(label, true)
    }

    /// A project without the archive folder, as a corpus that never archived
    /// a task has it: empty folders are not versioned.
    fn without_archive_folder(label: &str) -> Self {
        Self::build(label, false)
    }

    fn build(label: &str, archive_folder: bool) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("hodei-boards-{label}-{nanos}-{unique}"));
        fs::create_dir_all(&path).expect("create temp dir");
        let project = Self { path };
        project.write("backlog/config.yml", CONFIG);
        let mut directories = vec![
            "backlog/tasks",
            "backlog/docs",
            "backlog/decisions",
            "backlog/drafts",
        ];
        if archive_folder {
            directories.push("backlog/archive/tasks");
        }
        for directory in directories {
            fs::create_dir_all(project.path.join(directory)).expect("create project directory");
        }
        project
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, relative: &str, content: &str) {
        let target = self.path.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(target, content).expect("write fixture file");
    }

    fn write_bytes(&self, relative: &str, content: &[u8]) {
        let target = self.path.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(target, content).expect("write fixture file");
    }

    fn read(&self, relative: &str) -> String {
        fs::read_to_string(self.path.join(relative)).expect("read project file")
    }

    fn exists(&self, relative: &str) -> bool {
        self.path.join(relative).exists()
    }

    fn tree(&self) -> Vec<(String, String)> {
        let mut entries = Vec::new();
        let mut stack = vec![self.path.clone()];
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
                        .strip_prefix(&self.path)
                        .expect("relative path")
                        .to_string_lossy()
                        .to_string();
                    let bytes = fs::read(&path).expect("read file");
                    entries.push((relative, String::from_utf8_lossy(&bytes).to_string()));
                }
            }
        }
        entries.sort();
        entries
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_in(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .args(args)
        .current_dir(root)
        .env_remove("BACKLOG_CWD")
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf8 stderr")
}

fn task_markdown(id: &str, title: &str, status: &str, dependencies: &str, created: &str) -> String {
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\ncreated_date: '{created}'\ndependencies: {dependencies}\n---\n\n## Description\n\n{title} body.\n"
    )
}

#[test]
fn doctor_readonly_reports_the_findings_without_touching_the_corpus() {
    let project = TempProject::new("doctor-readonly");
    project.write(
        "backlog/tasks/task-1 - First.md",
        &task_markdown("task-1", "First", "To Do", "[]", "2026-01-01T00:00:00Z"),
    );
    project.write(
        "backlog/tasks/task-1 - Second.md",
        &task_markdown("task-1", "Second", "To Do", "[]", "2026-01-02T00:00:00Z"),
    );
    project.write(
        "backlog/completed/task-2 - Archived.md",
        &task_markdown("task-2", "Archived", "To Do", "[]", "2026-01-03T00:00:00Z"),
    );
    let before = project.tree();

    let output = run_in(project.path(), &["doctor"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "the doctor fails on findings"
    );
    let text = stdout(&output);
    assert!(
        text.contains("duplicate task ID group affects 2 files"),
        "{text}"
    );
    assert!(
        text.contains("stored outside backlog/archive/tasks"),
        "{text}"
    );
    assert!(text.contains("Run 'backlog doctor --fix'"), "{text}");

    assert_eq!(before, project.tree(), "the readonly doctor writes nothing");
}

#[test]
fn doctor_repair_renames_the_duplicate_and_preserves_the_other_records() {
    let project = TempProject::new("doctor-repair");
    project.write(
        "backlog/tasks/task-1 - First.md",
        &task_markdown("task-1", "First", "To Do", "[]", "2026-01-01T00:00:00Z"),
    );
    project.write(
        "backlog/tasks/task-1 - Second.md",
        &task_markdown("task-1", "Second", "To Do", "[]", "2026-01-02T00:00:00Z"),
    );
    let independent = task_markdown(
        "task-4",
        "Independent",
        "To Do",
        "[]",
        "2026-01-03T00:00:00Z",
    );
    project.write("backlog/tasks/task-4 - Independent.md", &independent);

    let output = run_in(project.path(), &["doctor", "--fix", "--yes"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("Repaired 1 duplicate task file."), "{text}");
    assert!(
        text.contains("Verification passed: no duplicate task IDs remain."),
        "{text}"
    );
    assert!(
        text.contains("backlog/tasks/task-1 - Second.md -> backlog/tasks/"),
        "{text}"
    );

    assert!(project.exists("backlog/tasks/task-1 - First.md"));
    assert!(!project.exists("backlog/tasks/task-1 - Second.md"));
    assert_eq!(
        project.read("backlog/tasks/task-4 - Independent.md"),
        independent,
        "a record the preview did not name keeps its bytes"
    );
    let listing = run_in(project.path(), &["task", "list", "--plain"]);
    let listing = stdout(&listing);
    assert!(listing.contains("TASK-1"), "{listing}");
    assert!(listing.contains("TASK-5"), "{listing}");
}

#[test]
fn doctor_moves_the_legacy_archived_folder_into_the_archive() {
    let project = TempProject::new("doctor-legacy");
    project.write(
        "backlog/tasks/task-1 - Active.md",
        &task_markdown("task-1", "Active", "To Do", "[]", "2026-01-01T00:00:00Z"),
    );
    let archived = task_markdown("task-2", "Archived", "To Do", "[]", "2026-01-02T00:00:00Z");
    project.write("backlog/completed/task-2 - Archived.md", &archived);

    let output = run_in(project.path(), &["doctor", "--fix", "--yes"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("Moved 1 archived task file into backlog/archive/tasks."),
        "{}",
        stdout(&output)
    );
    assert!(!project.exists("backlog/completed/task-2 - Archived.md"));
    assert_eq!(
        project.read("backlog/archive/tasks/task-2 - Archived.md"),
        archived,
        "the moved record keeps its bytes and its identity"
    );
}

#[test]
fn doctor_creates_the_archive_folder_before_moving_a_legacy_record() {
    let project = TempProject::without_archive_folder("doctor-legacy-no-archive");
    project.write(
        "backlog/tasks/task-1 - Active.md",
        &task_markdown("task-1", "Active", "To Do", "[]", "2026-01-01T00:00:00Z"),
    );
    let archived = task_markdown("task-2", "Archived", "To Do", "[]", "2026-01-02T00:00:00Z");
    project.write("backlog/completed/task-2 - Archived.md", &archived);

    let output = run_in(project.path(), &["doctor", "--fix", "--yes"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(
        stdout(&output).contains("Moved 1 archived task file into backlog/archive/tasks."),
        "{}",
        stdout(&output)
    );
    assert!(!project.exists("backlog/completed/task-2 - Archived.md"));
    assert_eq!(
        project.read("backlog/archive/tasks/task-2 - Archived.md"),
        archived,
        "the moved record keeps its bytes and its identity"
    );

    let files: Vec<String> = project.tree().into_iter().map(|(path, _)| path).collect();
    assert_eq!(
        files,
        vec![
            "backlog/archive/tasks/task-2 - Archived.md".to_string(),
            "backlog/config.yml".to_string(),
            "backlog/tasks/task-1 - Active.md".to_string(),
        ],
        "the repair leaves no unexpected file behind"
    );
}

#[test]
fn doctor_reports_an_unreadable_task_file_and_never_writes_it() {
    let project = TempProject::new("doctor-utf8");
    project.write(
        "backlog/tasks/task-1 - First.md",
        &task_markdown("task-1", "First", "To Do", "[]", "2026-01-01T00:00:00Z"),
    );
    let broken = b"---\nid: task-2\ntitle: Broken\nstatus: Done\ncreated_date: '2026-01-01T00:00:00Z'\ndependencies: []\n---\n\n## Description\n\nBad \xff byte.\n";
    project.write_bytes("backlog/tasks/task-2 - Broken.md", broken);

    let output = run_in(project.path(), &["doctor"]);
    assert_eq!(output.status.code(), Some(1));
    let text = stdout(&output);
    assert!(text.contains("Unreadable task files"), "{text}");
    assert!(text.contains("backlog/tasks/task-2 - Broken.md"), "{text}");

    let repair = run_in(project.path(), &["doctor", "--fix", "--yes"]);
    assert_eq!(repair.status.code(), Some(1));
    assert!(
        stderr(&repair).contains("cannot be repaired automatically"),
        "{}",
        stderr(&repair)
    );
    assert_eq!(
        fs::read(project.path().join("backlog/tasks/task-2 - Broken.md")).expect("read broken"),
        broken.to_vec(),
        "an unreadable record is never written"
    );
}

#[test]
fn cleanup_without_confirmation_archives_nothing() {
    let project = TempProject::new("cleanup-cancel");
    project.write(
        "backlog/tasks/task-1 - Done.md",
        &task_markdown("task-1", "Done", "Done", "[]", "2020-01-01T00:00:00Z"),
    );
    let before = project.tree();

    let output = run_in(project.path(), &["cleanup", "--age", "0"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(stdout(&output).contains("Nothing was archived."));
    assert_eq!(
        before,
        project.tree(),
        "an unconfirmed cleanup writes nothing"
    );
}

#[test]
fn cleanup_with_confirmation_archives_only_the_selection() {
    let project = TempProject::new("cleanup-selection");
    project.write(
        "backlog/tasks/task-1 - Old Done.md",
        &task_markdown("task-1", "Old Done", "Done", "[]", "2020-01-01T00:00:00Z"),
    );
    project.write(
        "backlog/tasks/task-2 - Recent Done.md",
        &task_markdown(
            "task-2",
            "Recent Done",
            "Done",
            "[]",
            "2026-12-01T00:00:00Z",
        ),
    );
    project.write(
        "backlog/tasks/task-3 - Open.md",
        &task_markdown("task-3", "Open", "To Do", "[]", "2026-01-01T00:00:00Z"),
    );

    let output = run_in(project.path(), &["cleanup", "--age", "30", "--yes"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(stdout(&output).contains("TASK-1"), "{}", stdout(&output));
    assert!(!stdout(&output).contains("TASK-2"), "{}", stdout(&output));
    assert!(!stdout(&output).contains("TASK-3"), "{}", stdout(&output));

    assert!(!project.exists("backlog/tasks/task-1 - Old Done.md"));
    assert!(project.exists("backlog/archive/tasks/task-1 - Old Done.md"));
    assert!(project.exists("backlog/tasks/task-2 - Recent Done.md"));
    assert!(project.exists("backlog/tasks/task-3 - Open.md"));
}

#[test]
fn handlers_and_cli_share_one_use_case() {
    let project = TempProject::new("doctor-handlers");
    project.write(
        "backlog/tasks/task-1 - First.md",
        &task_markdown("task-1", "First", "To Do", "[]", "2026-01-01T00:00:00Z"),
    );
    project.write(
        "backlog/tasks/task-1 - Second.md",
        &task_markdown("task-1", "Second", "To Do", "[]", "2026-01-02T00:00:00Z"),
    );
    let context = ProjectContext::open(project.path()).expect("open project");
    let handlers = DoctorHandlers::new(context);

    let report = handlers.diagnose().expect("diagnose");
    assert_eq!(report.duplicate_tasks.len(), 1);
    assert_eq!(report.duplicate_tasks[0].id, "TASK-1");
    assert_eq!(report.duplicate_tasks[0].paths.len(), 2);

    let plan = handlers.preview_repair().expect("preview");
    assert_eq!(plan.changes.len(), 1);
    assert!(plan.repairable());

    let outcome = handlers.apply_repair(&plan).expect("apply");
    assert_eq!(outcome.repaired.len(), 1);
    assert!(outcome.failures.is_empty());
    assert!(project.exists("backlog/tasks/task-2 - Second.md"));

    let after = handlers.diagnose().expect("diagnose after repair");
    assert!(after.duplicate_tasks.is_empty());
}

#[test]
fn repair_refuses_to_replace_a_target_that_is_already_taken() {
    let project = TempProject::new("doctor-collision");
    project.write(
        "backlog/tasks/task-1 - First.md",
        &task_markdown("task-1", "First", "To Do", "[]", "2026-01-01T00:00:00Z"),
    );
    project.write(
        "backlog/tasks/task-1 - Second.md",
        &task_markdown("task-1", "Second", "To Do", "[]", "2026-01-02T00:00:00Z"),
    );
    let taken = "not a task document\n";
    project.write("backlog/tasks/task-2 - Second.md", taken);

    let context = ProjectContext::open(project.path()).expect("open project");
    let handlers = DoctorHandlers::new(context);
    let plan = handlers.preview_repair().expect("preview");
    assert!(!plan.repairable());
    assert!(
        plan.blocked_reasons
            .iter()
            .any(|reason| reason.contains("target file already exists")),
        "{:?}",
        plan.blocked_reasons
    );

    let outcome = handlers.apply_repair(&plan).expect("apply");
    assert!(outcome.repaired.is_empty());
    assert_eq!(project.read("backlog/tasks/task-2 - Second.md"), taken);
    assert!(project.exists("backlog/tasks/task-1 - Second.md"));
}

#[test]
fn repair_fingerprint_changes_when_an_id_or_target_is_taken_after_preview() {
    let project = TempProject::new("doctor-fingerprint");
    project.write(
        "backlog/tasks/task-1 - First.md",
        &task_markdown("task-1", "First", "To Do", "[]", "2026-01-01T00:00:00Z"),
    );
    project.write(
        "backlog/tasks/task-1 - Second.md",
        &task_markdown("task-1", "Second", "To Do", "[]", "2026-01-02T00:00:00Z"),
    );
    project.write(
        "backlog/tasks/task-9 - Independent.md",
        &task_markdown(
            "task-9",
            "Independent",
            "To Do",
            "[]",
            "2026-01-03T00:00:00Z",
        ),
    );
    let context = ProjectContext::open(project.path()).expect("open project");
    let handlers = DoctorHandlers::new(context);

    let plan = handlers.preview_repair().expect("preview");
    assert!(plan.repairable());
    assert_eq!(plan.changes.len(), 1);
    assert_eq!(plan.changes[0].new_id, "TASK-10");

    // Another record takes the assigned identity by a different path: the
    // next preview assigns a different ID, so its fingerprint must differ.
    project.write(
        "backlog/archive/tasks/task-10 - Other.md",
        &task_markdown("task-10", "Other", "To Do", "[]", "2026-01-04T00:00:00Z"),
    );
    let shifted = handlers.preview_repair().expect("shifted preview");
    assert_ne!(plan.fingerprint, shifted.fingerprint);
    assert_eq!(shifted.changes[0].new_id, "TASK-11");

    // The new target path itself is taken: the plan becomes blocked and its
    // fingerprint differs again, so a preview fingerprint can never be
    // spent on renames nobody previewed.
    project.write("backlog/tasks/task-11 - Second.md", "not a task document\n");
    let blocked = handlers.preview_repair().expect("blocked preview");
    assert_ne!(shifted.fingerprint, blocked.fingerprint);
    assert!(!blocked.repairable());

    let outcome = handlers.apply_repair(&blocked).expect("apply blocked");
    assert!(outcome.repaired.is_empty());
    assert!(project.exists("backlog/tasks/task-1 - Second.md"));
    assert_eq!(
        project.read("backlog/tasks/task-11 - Second.md"),
        "not a task document\n"
    );
}

#[cfg(unix)]
#[test]
fn repair_rolls_back_applied_renames_when_a_later_candidate_cannot_be_written() {
    use std::os::unix::fs::PermissionsExt;

    let project = TempProject::new("doctor-rollback");
    let second = task_markdown("task-1", "Second", "To Do", "[]", "2026-01-02T00:00:00Z");
    let third = task_markdown("task-1", "Third", "To Do", "[]", "2026-01-03T00:00:00Z");
    project.write(
        "backlog/tasks/task-1 - First.md",
        &task_markdown("task-1", "First", "To Do", "[]", "2026-01-01T00:00:00Z"),
    );
    project.write("backlog/tasks/task-1 - Second.md", &second);
    project.write("backlog/archive/tasks/task-1 - Third.md", &third);
    let context = ProjectContext::open(project.path()).expect("open project");
    let handlers = DoctorHandlers::new(context);

    let plan = handlers.preview_repair().expect("preview");
    assert!(plan.repairable());
    assert_eq!(plan.changes.len(), 2);

    // The archive folder refuses writes after the preview: applying the
    // second rename (into the archive) fails, so the first rename (on the
    // board) must be rolled back instead of staying applied.
    let archive_dir = project.path().join("backlog/archive/tasks");
    fs::set_permissions(&archive_dir, fs::Permissions::from_mode(0o555))
        .expect("make archive read-only");
    let result = handlers.apply_repair(&plan);
    fs::set_permissions(&archive_dir, fs::Permissions::from_mode(0o755))
        .expect("restore archive permissions");

    assert!(result.is_err(), "a failed candidate fails the whole repair");
    assert_eq!(
        project.read("backlog/tasks/task-1 - Second.md"),
        second,
        "the applied rename was rolled back byte for byte"
    );
    assert!(!project.exists("backlog/tasks/task-2 - Second.md"));
    assert_eq!(
        project.read("backlog/archive/tasks/task-1 - Third.md"),
        third
    );
    assert!(!project.exists("backlog/archive/tasks/task-3 - Third.md"));
}

#[test]
fn cleanup_handler_selects_without_archiving_when_the_call_does_not_confirm() {
    let project = TempProject::new("doctor-cleanup-handler");
    project.write(
        "backlog/tasks/task-1 - Done.md",
        &task_markdown("task-1", "Done", "Done", "[]", "2020-01-01T00:00:00Z"),
    );
    let context = ProjectContext::open(project.path()).expect("open project");
    let handlers = DoctorHandlers::new(context);

    let candidates = handlers.select_cleanup_candidates(0).expect("select");
    assert_eq!(candidates, vec!["TASK-1".to_string()]);

    let outcome = handlers
        .cleanup(CleanupRequest {
            age_days: 0,
            confirmed: false,
            dry_run: false,
        })
        .expect("cleanup");
    assert!(outcome.cancelled);
    assert!(outcome.archived.is_empty());
    assert!(project.exists("backlog/tasks/task-1 - Done.md"));
}

#[test]
fn archive_terminal_tasks_archives_only_the_listed_tasks_still_on_the_board() {
    let project = TempProject::new("doctor-archive-listed");
    project.write(
        "backlog/tasks/task-1 - Done.md",
        &task_markdown("TASK-1", "Done", "Done", "[]", "2020-01-01T00:00:00Z"),
    );
    project.write(
        "backlog/tasks/task-2 - Reopened.md",
        &task_markdown("TASK-2", "Reopened", "To Do", "[]", "2020-01-01T00:00:00Z"),
    );
    project.write(
        "backlog/tasks/task-3 - Blocked.md",
        &task_markdown("TASK-3", "Blocked", "Done", "[]", "2020-01-01T00:00:00Z"),
    );
    project.write(
        "backlog/archive/tasks/task-3 - Blocked.md",
        &task_markdown("TASK-99", "Taken", "Done", "[]", "2020-01-01T00:00:00Z"),
    );
    let context = ProjectContext::open(project.path()).expect("open project");
    let handlers = DoctorHandlers::new(context);

    let outcome = handlers
        .archive_terminal_tasks(&[
            "TASK-1".to_string(),
            "TASK-2".to_string(),
            "TASK-3".to_string(),
            "TASK-9".to_string(),
        ])
        .expect("archive listed");

    assert_eq!(outcome.archived, vec!["TASK-1".to_string()]);
    assert_eq!(
        outcome.skipped,
        vec![
            ("TASK-2".to_string(), "its status is now To Do".to_string()),
            (
                "TASK-9".to_string(),
                "it is no longer on the board".to_string()
            ),
        ]
    );
    assert_eq!(outcome.failed.len(), 1);
    assert_eq!(outcome.failed[0].0, "TASK-3");
    assert!(project.exists("backlog/archive/tasks/task-1 - Done.md"));
    assert!(project.exists("backlog/tasks/task-2 - Reopened.md"));
    assert!(project.exists("backlog/tasks/task-3 - Blocked.md"));
}
