//! Integration tests for preserving task creation/editing, identity resolution,
//! lock contention and expected-revision checks.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::locks::{acquire_task_lock, sha256_hex};
use hodei_boards_backlog::{parse_task, ProjectContext};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = r#"project_name: "Mutation Tests"
default_status: "To Do"
statuses: ["To Do", "In Progress", "Done"]
labels: []
date_format: "yyyy-mm-dd"
max_column_width: 20
default_editor: "/usr/bin/msedit"
auto_open_browser: true
default_port: 6420
browser_hostname: "127.0.0.1"
remote_operations: false
auto_commit: false
filesystem_only: true
bypass_git_hooks: false
check_active_branches: false
active_branch_days: 30
task_prefix: "task"
"#;

const TASK_BASE: &str = r#"---
id: TASK-1
title: Original
status: To Do
assignee: []
created_date: '2026-01-01T00:00:00Z'
labels: []
dependencies: []
---

## Description

Original description.
"#;

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(root.join("backlog/tasks")).expect("create tasks dir");
    fs::create_dir_all(root.join("backlog/archive/tasks")).expect("create archive dir");
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    root
}

fn write_task(project: &Path, name: &str, content: &str) -> PathBuf {
    let path = project.join("backlog/tasks").join(name);
    fs::write(&path, content).expect("write task fixture");
    path
}

fn command(project: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args);
    command
}

fn run(project: &Path, args: &[&str]) -> Output {
    command(project, args).output().expect("run hodei-boards")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn collect_files(root: &Path) -> BTreeSet<PathBuf> {
    fn visit(base: &Path, current: &Path, found: &mut BTreeSet<PathBuf>) {
        for entry in fs::read_dir(current).expect("read dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.is_dir() {
                visit(base, &path, found);
            } else if path.is_file() {
                found.insert(path.strip_prefix(base).expect("relative").to_path_buf());
            }
        }
    }
    let mut found = BTreeSet::new();
    visit(root, root, &mut found);
    found
}

#[test]
fn edit_preserves_unknown_metadata_and_crlf_bytes() {
    let project = unique_project("crlf");
    let lf = r#"---
id: TASK-1
title: Original
status: To Do
assignee: [@alex]
created_date: '2026-01-01'
labels: []
dependencies: []
# external approval
approval:
  origin:
    app: example-capture
  state: awaiting
  version: 1.10
  checks: [one, 'two']
  note: |
    title: text inside a value
    ---
reviewed: 2026-02-01
code: 007
ratio: 1.10
values: [one, 'two'] # keep flow style
external: &external {ratio: 1.10}
external_copy: *external
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Original body
<!-- SECTION:DESCRIPTION:END -->

## Extra Notes

Keep this section.
"#;
    let crlf = lf.replace('\n', "\r\n");
    let path = write_task(&project, "task-1 - Original.md", &crlf);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(stdout(&output).contains("Updated task TASK-1"));

    let bytes = fs::read(&path).expect("read edited task");
    assert!(
        !bytes
            .iter()
            .enumerate()
            .any(|(index, byte)| *byte == b'\n' && (index == 0 || bytes[index - 1] != b'\r')),
        "edited file must keep CRLF line endings: {}",
        String::from_utf8_lossy(&bytes)
    );
    let text = String::from_utf8(bytes.clone()).expect("utf8");
    let unknown = "# external approval\r\napproval:\r\n  origin:\r\n    app: example-capture\r\n  state: awaiting\r\n  version: 1.10\r\n  checks: [one, 'two']\r\n  note: |\r\n    title: text inside a value\r\n    ---\r\nreviewed: 2026-02-01\r\ncode: 007\r\nratio: 1.10\r\nvalues: [one, 'two'] # keep flow style\r\nexternal: &external {ratio: 1.10}\r\nexternal_copy: *external\r\n";
    assert!(
        text.contains(unknown),
        "unknown frontmatter must keep raw bytes: {text}"
    );
    let body = "## Description\r\n\r\n<!-- SECTION:DESCRIPTION:BEGIN -->\r\nOriginal body\r\n<!-- SECTION:DESCRIPTION:END -->\r\n\r\n## Extra Notes\r\n\r\nKeep this section.\r\n";
    assert!(
        text.contains(body),
        "untouched body must keep bytes: {text}"
    );
    let parsed = parse_task(&text, Some(&path)).expect("parse edited task");
    assert_eq!(parsed.id, "TASK-1");
    assert_eq!(parsed.title, "Original");
    assert_eq!(parsed.status, "In Progress");
    let _ = fs::remove_dir_all(project);
}

#[test]
fn edit_preserves_utf8_bom_and_unknown_metadata() {
    let project = unique_project("bom");
    let content = format!(
        "\u{feff}{}",
        TASK_BASE.replace(
            "dependencies: []",
            "dependencies: []\ncustom_field: keep-me\n"
        )
    );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));

    let bytes = fs::read(&path).expect("read edited BOM task");
    assert!(
        bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
        "BOM must remain at the start of the file"
    );
    let text = String::from_utf8(bytes[3..].to_vec()).expect("utf8 after BOM");
    assert!(
        text.starts_with("---\n"),
        "frontmatter must stay frontmatter after BOM: {text}"
    );
    assert!(
        text.contains("custom_field: keep-me\n"),
        "unknown metadata must stay in frontmatter: {text}"
    );
    assert!(
        text.contains("## Description\n\nOriginal description.\n"),
        "body must stay in the body section: {text}"
    );
    let parsed = parse_task(&String::from_utf8(bytes).expect("utf8"), Some(&path))
        .expect("parse edited BOM task");
    assert_eq!(parsed.id, "TASK-1");
    assert_eq!(parsed.status, "In Progress");
    let _ = fs::remove_dir_all(project);
}

#[test]
fn anchor_reference_is_rejected_even_with_decoy_comment() {
    let project = unique_project("anchor-comment");
    let content = TASK_BASE
        .replace("title: Original", "title: &title Original")
        .replace(
            "dependencies: []",
            "dependencies: []\n# &title\nnote: |\n  &title\nowner: *title",
        );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read anchor task");
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(output.status.code(), Some(1));
    let error = stderr(&output);
    assert!(
        error.contains(
            "Cannot save TASK-1: the update would break a YAML reference in preserved frontmatter."
        ),
        "{error}"
    );
    assert_eq!(fs::read(&path).expect("unchanged anchor task"), before);
    let _ = fs::remove_dir_all(project);
}

#[test]
fn unparseable_duplicate_fails_closed() {
    let project = unique_project("unparseable");
    let valid = write_task(
        &project,
        "task-1 - A.md",
        &TASK_BASE.replace("title: Original", "title: A"),
    );
    let broken = write_task(
        &project,
        "task-001 - B.md",
        &TASK_BASE
            .replace("id: TASK-1", "id: TASK-001")
            .replace("title: Original", "title: B")
            .replace("dependencies: []", "dependencies: not-a-list"),
    );
    let valid_before = fs::read(&valid).expect("read valid");
    let broken_before = fs::read(&broken).expect("read broken");

    let output = run(&project, &["task", "edit", "1", "--status", "Done"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(!stderr(&output).is_empty());
    assert_eq!(fs::read(&valid).expect("valid unchanged"), valid_before);
    assert_eq!(fs::read(&broken).expect("broken unchanged"), broken_before);
    let _ = fs::remove_dir_all(project);
}

#[test]
fn zero_padded_ids_prefixes_and_dotted_routes_resolve() {
    let project = unique_project("padded");
    let config = CONFIG.replace(
        "task_prefix: \"task\"\n",
        "task_prefix: \"BACK\"\nzero_padded_ids: 3\n",
    );
    fs::write(project.join("backlog/config.yml"), config).expect("write config");

    let created = run(&project, &["task", "create", "First"]);
    assert!(created.status.success(), "stderr: {}", stderr(&created));
    assert!(stdout(&created).contains("Created task BACK-001"));

    let child = run(&project, &["task", "create", "Child", "--parent", "1"]);
    assert!(child.status.success(), "stderr: {}", stderr(&child));
    assert!(stdout(&child).contains("Created task BACK-001.01"));

    let child_plain = run(
        &project,
        &["task", "create", "PlainChild", "--parent", "1", "--plain"],
    );
    assert!(
        child_plain.status.success(),
        "stderr: {}",
        stderr(&child_plain)
    );
    let plain = stdout(&child_plain);
    assert!(plain.contains("Parent: BACK-001\n"), "plain: {plain}");
    assert!(
        !plain.contains("Parent: BACK-001 - First"),
        "create plain must not attach parent title: {plain}"
    );

    let view_numeric = run(&project, &["task", "view", "001.01", "--plain"]);
    assert!(
        view_numeric.status.success(),
        "stderr: {}",
        stderr(&view_numeric)
    );
    let view_text = stdout(&view_numeric);
    assert!(
        view_text.contains("Task BACK-001.01 - Child"),
        "{view_text}"
    );
    assert!(
        view_text.contains("Parent: BACK-001 - First"),
        "{view_text}"
    );

    let view_prefix = run(&project, &["task", "view", "back-001", "--plain"]);
    assert!(
        view_prefix.status.success(),
        "stderr: {}",
        stderr(&view_prefix)
    );
    assert!(stdout(&view_prefix).contains("Task BACK-001 - First"));

    let edit = run(
        &project,
        &[
            "task",
            "edit",
            "1.1",
            "--assignee",
            "@bob",
            "--add-label",
            "alpha",
        ],
    );
    assert!(edit.status.success(), "stderr: {}", stderr(&edit));
    assert!(stdout(&edit).contains("Updated task BACK-001.01"));

    let edit_case = run(
        &project,
        &["task", "edit", "back-001.01", "--add-label", "beta"],
    );
    assert!(edit_case.status.success(), "stderr: {}", stderr(&edit_case));

    let child_path = project.join("backlog/tasks/back-001.01 - Child.md");
    let child_text = fs::read_to_string(&child_path).expect("read child");
    let parsed = parse_task(&child_text, Some(&child_path)).expect("parse child");
    assert_eq!(parsed.id, "BACK-001.01");
    assert!(parsed.assignee.iter().any(|value| value == "@bob"));
    assert!(parsed.labels.iter().any(|value| value == "alpha"));
    assert!(parsed.labels.iter().any(|value| value == "beta"));
    let _ = fs::remove_dir_all(project);
}

#[test]
fn ambiguous_identity_fails_closed_without_touching_files() {
    let project = unique_project("ambiguous");
    let first = write_task(
        &project,
        "task-1 - A.md",
        &TASK_BASE.replace("title: Original", "title: A"),
    );
    let second = write_task(
        &project,
        "task-001 - B.md",
        &TASK_BASE
            .replace("id: TASK-1", "id: TASK-001")
            .replace("title: Original", "title: B"),
    );
    let first_bytes = fs::read(&first).expect("read first");
    let second_bytes = fs::read(&second).expect("read second");
    let before_files = collect_files(&project);

    let edit = run(&project, &["task", "edit", "1", "--status", "Done"]);
    assert_eq!(edit.status.code(), Some(1));
    let edit_err = stderr(&edit);
    assert!(
        edit_err.contains("Task ID TASK-1 is ambiguous; 2 files match:"),
        "{edit_err}"
    );
    assert!(edit_err.contains("Run 'backlog doctor' to preview a safe repair."));
    assert_eq!(fs::read(&first).expect("first"), first_bytes);
    assert_eq!(fs::read(&second).expect("second"), second_bytes);
    assert_eq!(collect_files(&project), before_files);

    let view = run(&project, &["task", "view", "1", "--plain"]);
    assert_eq!(view.status.code(), Some(1));
    assert!(stderr(&view).contains("Task ID TASK-1 is ambiguous; 2 files match:"));
    assert_eq!(fs::read(&first).expect("first"), first_bytes);
    assert_eq!(fs::read(&second).expect("second"), second_bytes);
    let _ = fs::remove_dir_all(project);
}

#[test]
fn anchor_and_merge_references_are_rejected_before_writing() {
    let anchor_project = unique_project("anchor");
    let anchor_content = TASK_BASE
        .replace("title: Original", "title: &title Original")
        .replace("dependencies: []", "dependencies: []\nowner: *title");
    let anchor_path = write_task(&anchor_project, "task-1 - Original.md", &anchor_content);
    let anchor_bytes = fs::read(&anchor_path).expect("read anchor task");
    let anchor_files = collect_files(&anchor_project);
    let anchor = run(
        &anchor_project,
        &["task", "edit", "1", "--status", "In Progress"],
    );
    assert_eq!(anchor.status.code(), Some(1));
    let anchor_err = stderr(&anchor);
    assert!(
        anchor_err.contains(
            "Cannot save TASK-1: the update would break a YAML reference in preserved frontmatter."
        ),
        "{anchor_err}"
    );
    assert!(anchor_err.contains("No changes were applied."));
    assert_eq!(fs::read(&anchor_path).expect("anchor bytes"), anchor_bytes);
    assert_eq!(collect_files(&anchor_project), anchor_files);
    let _ = fs::remove_dir_all(anchor_project);

    let merge_project = unique_project("merge");
    let merge_content = TASK_BASE.replace(
        "dependencies: []",
        "dependencies: []\ndefaults: &defaults {due_date: 2026-02-01}\n<<: *defaults",
    );
    let merge_path = write_task(&merge_project, "task-1 - Original.md", &merge_content);
    let merge_bytes = fs::read(&merge_path).expect("read merge task");
    let merge_files = collect_files(&merge_project);
    let merge = run(&merge_project, &["task", "edit", "1", "--clear-due-date"]);
    assert_eq!(merge.status.code(), Some(1));
    let merge_err = stderr(&merge);
    assert!(
        merge_err.contains(
            "Cannot save TASK-1: a preserved YAML reference prevents applying the requested change to \"due_date\"."
        ),
        "{merge_err}"
    );
    assert!(merge_err.contains("No changes were applied."));
    assert_eq!(fs::read(&merge_path).expect("merge bytes"), merge_bytes);
    assert_eq!(collect_files(&merge_project), merge_files);
    let _ = fs::remove_dir_all(merge_project);
}

#[test]
fn expected_revision_rejects_external_change_after_lock_reread() {
    let project = unique_project("revision");
    let path = write_task(&project, "task-1 - Original.md", TASK_BASE);

    let revision = sha256_hex(&fs::read(&path).expect("read initial"));
    let valid = run(
        &project,
        &[
            "task",
            "edit",
            "1",
            "--expected-revision",
            &revision,
            "--add-label",
            "fresh",
        ],
    );
    assert!(valid.status.success(), "stderr: {}", stderr(&valid));
    let after_valid = fs::read(&path).expect("read after valid edit");
    let valid_parsed = parse_task(
        std::str::from_utf8(&after_valid).expect("utf8"),
        Some(&path),
    )
    .expect("parse");
    assert!(valid_parsed.labels.iter().any(|label| label == "fresh"));
    let stale_revision = sha256_hex(&after_valid);

    let original = String::from_utf8(after_valid).expect("utf8");
    let externally_changed = original.replace(
        "dependencies: []\n",
        "dependencies: []\nexternal_note: changed-outside\n",
    );
    assert_ne!(original, externally_changed);
    fs::write(&path, &externally_changed).expect("external change");
    let external_bytes = fs::read(&path).expect("read external");
    let stale = run(
        &project,
        &[
            "task",
            "edit",
            "1",
            "--expected-revision",
            &stale_revision,
            "--add-label",
            "stale",
        ],
    );
    assert_eq!(stale.status.code(), Some(1));
    let stale_err = stderr(&stale);
    assert!(
        stale_err
            .contains("Task TASK-1 has changed. Refresh and discard your edits before saving."),
        "{stale_err}"
    );
    assert!(stale_err.contains("No changes were applied."));
    assert_eq!(fs::read(&path).expect("stale read"), external_bytes);
    let rejected = parse_task(&externally_changed, Some(&path)).expect("parse rejected");
    assert!(!rejected.labels.iter().any(|label| label == "stale"));

    let external_revision = sha256_hex(&external_bytes);
    let context = ProjectContext::open(&project).expect("open project");
    let guard = acquire_task_lock(&context, "TASK-1", &path).expect("hold task lock");
    let blocked = run(
        &project,
        &[
            "task",
            "edit",
            "1",
            "--expected-revision",
            &external_revision,
            "--add-label",
            "blocked",
        ],
    );
    assert_eq!(blocked.status.code(), Some(1));
    let blocked_err = stderr(&blocked);
    assert!(
        blocked_err.contains(
            "Edit failed: TASK-1 is being modified by another process; retry if appropriate."
        ),
        "lock contention must be reported before revision comparison: {blocked_err}"
    );
    assert_eq!(fs::read(&path).expect("blocked read"), external_bytes);
    drop(guard);

    let retried = run(
        &project,
        &[
            "task",
            "edit",
            "1",
            "--expected-revision",
            &external_revision,
            "--add-label",
            "blocked",
        ],
    );
    assert!(retried.status.success(), "stderr: {}", stderr(&retried));
    let final_text = fs::read_to_string(&path).expect("read final");
    assert!(final_text.contains("external_note: changed-outside"));
    let final_parsed = parse_task(&final_text, Some(&path)).expect("parse final");
    assert!(final_parsed.labels.iter().any(|label| label == "blocked"));
    let _ = fs::remove_dir_all(project);
}

#[test]
fn held_task_lock_returns_contract_error_and_releases() {
    let project = unique_project("lock");
    let path = write_task(&project, "task-1 - Original.md", TASK_BASE);
    let before = fs::read(&path).expect("read before");

    let context = ProjectContext::open(&project).expect("open project");
    let guard = acquire_task_lock(&context, "TASK-1", &path).expect("acquire lock");
    let contended = run(&project, &["task", "edit", "1", "--status", "Done"]);
    assert_eq!(contended.status.code(), Some(1));
    assert!(stderr(&contended).contains(
        "Edit failed: TASK-1 is being modified by another process; retry if appropriate."
    ));
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    drop(guard);

    let retried = run(&project, &["task", "edit", "1", "--status", "Done"]);
    assert!(retried.status.success(), "stderr: {}", stderr(&retried));
    let after = fs::read_to_string(&path).expect("read after");
    let parsed = parse_task(&after, Some(&path)).expect("parse after");
    assert_eq!(parsed.status, "Done");
    let _ = fs::remove_dir_all(project);
}

#[test]
fn concurrent_creates_allocate_unique_ids() {
    let project = unique_project("create-race");
    let mut children = Vec::new();
    for index in 0..8 {
        let title = format!("Concurrent {index}");
        let child = command(&project, &["task", "create", &title])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn create");
        children.push(child);
    }
    let mut ids = BTreeSet::new();
    for child in children {
        let output = child.wait_with_output().expect("wait create");
        assert!(
            output.status.success(),
            "create failed: {}",
            stderr(&output)
        );
        let text = stdout(&output);
        let id = text
            .lines()
            .find_map(|line| line.strip_prefix("Created task "))
            .map(str::trim)
            .expect("created id")
            .to_string();
        assert!(ids.insert(id), "duplicate ID allocated: {text}");
    }
    assert_eq!(ids.len(), 8);
    let expected: BTreeSet<String> = (1..=8).map(|number| format!("TASK-{number}")).collect();
    assert_eq!(ids, expected);
    let tasks: Vec<PathBuf> = fs::read_dir(project.join("backlog/tasks"))
        .expect("read tasks")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    assert_eq!(tasks.len(), 8);
    let _ = fs::remove_dir_all(project);
}

#[test]
fn concurrent_edits_never_lose_successful_updates() {
    let project = unique_project("edit-race");
    let created = run(&project, &["task", "create", "Race target"]);
    assert!(created.status.success(), "stderr: {}", stderr(&created));
    let task_path = fs::read_dir(project.join("backlog/tasks"))
        .expect("read tasks")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "md"))
        .expect("created task file");

    let mut children = Vec::new();
    for index in 0..16 {
        let label = format!("label-{index}");
        let child = command(&project, &["task", "edit", "1", "--add-label", &label])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn edit");
        children.push((label, child));
    }

    let mut succeeded = Vec::new();
    let mut contended = Vec::new();
    for (label, child) in children {
        let output = child.wait_with_output().expect("wait edit");
        if output.status.success() {
            assert!(stdout(&output).contains("Updated task TASK-1"));
            succeeded.push(label);
        } else {
            assert_eq!(output.status.code(), Some(1), "unexpected exit");
            let error = stderr(&output);
            assert!(
                error.contains(
                    "Edit failed: TASK-1 is being modified by another process; retry if appropriate."
                ),
                "unexpected contention error: {error}"
            );
            contended.push(label);
        }
    }
    assert!(
        !succeeded.is_empty(),
        "at least one process must edit successfully"
    );

    let final_text = fs::read_to_string(&task_path).expect("read final task");
    let parsed = parse_task(&final_text, Some(&task_path)).expect("parse final task");
    for label in &succeeded {
        assert!(
            parsed.labels.iter().any(|value| value == label),
            "successful update {label} was lost: {final_text}"
        );
    }
    for label in &contended {
        assert!(
            !parsed.labels.iter().any(|value| value == label),
            "contended edit {label} must not be applied: {final_text}"
        );
    }
    assert_eq!(parsed.labels.len(), succeeded.len());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn owned_field_anchor_and_alias_are_rejected_fail_closed() {
    let anchor_project = unique_project("owned-anchor");
    let anchor_content = TASK_BASE.replace("title: Original", "title: &title Owned");
    let anchor_path = write_task(&anchor_project, "task-1 - Original.md", &anchor_content);
    let anchor_before = fs::read(&anchor_path).expect("read anchor task");
    let anchor = run(
        &anchor_project,
        &["task", "edit", "1", "--status", "In Progress"],
    );
    assert_eq!(anchor.status.code(), Some(1));
    let anchor_err = stderr(&anchor);
    assert!(
        anchor_err.contains(
            "Cannot save TASK-1: an owned frontmatter field uses a YAML anchor, alias or merge"
        ),
        "{anchor_err}"
    );
    assert!(anchor_err.contains("No changes were applied."));
    assert_eq!(fs::read(&anchor_path).expect("unchanged"), anchor_before);
    assert!(
        !anchor_project.join("backlog/.locks").exists(),
        "rejected YAML edit must not create backlog/.locks"
    );
    let _ = fs::remove_dir_all(anchor_project);

    let alias_project = unique_project("owned-alias");
    let alias_content = TASK_BASE
        .replace("title: Original", "title: *holder")
        .replace(
            "dependencies: []",
            "dependencies: []\nholder: &holder Value",
        );
    let alias_path = write_task(&alias_project, "task-1 - Original.md", &alias_content);
    let alias_before = fs::read(&alias_path).expect("read alias task");
    let alias = run(
        &alias_project,
        &["task", "edit", "1", "--status", "In Progress"],
    );
    assert_eq!(alias.status.code(), Some(1));
    let alias_err = stderr(&alias);
    assert!(
        alias_err.contains(
            "Cannot save TASK-1: an owned frontmatter field uses a YAML anchor, alias or merge"
        ),
        "{alias_err}"
    );
    assert_eq!(fs::read(&alias_path).expect("unchanged"), alias_before);
    let _ = fs::remove_dir_all(alias_project);
}

#[test]
fn merge_supplying_always_serialized_owned_key_is_rejected() {
    let project = unique_project("merge-owned");
    let content = TASK_BASE.replace("title: Original\n", "").replace(
        "dependencies: []",
        "dependencies: []\ndefaults: &defaults {title: MergeTitle}\n<<: *defaults",
    );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read merge task");
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(output.status.code(), Some(1));
    let error = stderr(&output);
    assert!(
        error.contains("Cannot save TASK-1: a preserved YAML merge supplies \"title\""),
        "{error}"
    );
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    let _ = fs::remove_dir_all(project);
}

#[test]
fn merge_due_date_does_not_block_unrelated_status_edit() {
    let project = unique_project("merge-status");
    let content = TASK_BASE.replace(
        "dependencies: []",
        "dependencies: []\ndefaults: &defaults {due_date: 2026-02-01}\n<<: *defaults",
    );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let text = fs::read_to_string(&path).expect("read merge task");
    assert!(text.contains("<<: *defaults"), "{text}");
    assert!(text.contains("defaults: &defaults {due_date: 2026-02-01}"));
    assert!(text.contains("status: In Progress"), "{text}");
    assert!(
        !text.lines().any(|line| line.starts_with("due_date:")),
        "merged due_date must not be rewritten as an owned field: {text}"
    );
    let _ = fs::remove_dir_all(project);
}

#[test]
fn edit_follows_task_symlink_and_preserves_the_link() {
    use std::os::unix::fs::symlink;

    let project = unique_project("symlink");
    fs::create_dir_all(project.join("storage")).expect("create storage dir");
    let real = project.join("storage/task-1.md");
    fs::write(&real, TASK_BASE).expect("write target task");
    let link = project.join("backlog/tasks/task-1 - Original.md");
    symlink("../../storage/task-1.md", &link).expect("create task symlink");

    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(
        fs::symlink_metadata(&link)
            .expect("link meta")
            .file_type()
            .is_symlink(),
        "task path must stay a symlink"
    );
    assert_eq!(
        fs::read_link(&link).expect("link target"),
        PathBuf::from("../../storage/task-1.md")
    );
    let target = fs::read_to_string(&real).expect("read target");
    assert!(target.contains("status: In Progress"), "{target}");

    let renamed = run(&project, &["task", "edit", "1", "--title", "Renamed Title"]);
    assert!(renamed.status.success(), "stderr: {}", stderr(&renamed));
    let new_link = project.join("backlog/tasks/task-1 - Renamed-Title.md");
    assert!(
        fs::symlink_metadata(&new_link)
            .expect("renamed link meta")
            .file_type()
            .is_symlink(),
        "renamed task path must stay a symlink"
    );
    assert_eq!(
        fs::read_link(&new_link).expect("renamed link target"),
        PathBuf::from("../../storage/task-1.md")
    );
    assert!(fs::symlink_metadata(&link).is_err(), "old link is renamed");
    let target = fs::read_to_string(&real).expect("read target after rename");
    assert!(target.contains("title: Renamed Title"), "{target}");
    let _ = fs::remove_dir_all(project);
}

#[test]
fn transitive_merge_supplying_owned_key_is_rejected() {
    let project = unique_project("merge-transitive");
    let content = TASK_BASE
        .replace("title: Original\n", "")
        .replace(
            "dependencies: []",
            "dependencies: []\nbase: &base {title: MergeTitle}\ndefaults: &defaults {<<: *base}\n<<: *defaults",
        );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read transitive merge task");
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(output.status.code(), Some(1));
    let error = stderr(&output);
    assert!(
        error.contains("Cannot save TASK-1: a preserved YAML merge supplies \"title\""),
        "{error}"
    );
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn symlink_title_rename_failure_restores_link() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let project = unique_project("symlink-fail");
    let storage = project.join("storage");
    fs::create_dir_all(&storage).expect("create storage dir");
    let real = storage.join("task-1.md");
    fs::write(&real, TASK_BASE).expect("write target task");
    let link = project.join("backlog/tasks/task-1 - Original.md");
    symlink("../../storage/task-1.md", &link).expect("create task symlink");
    let target_before = fs::read(&real).expect("read target");

    let mut permissions = fs::metadata(&storage).expect("stat storage").permissions();
    permissions.set_mode(0o555);
    fs::set_permissions(&storage, permissions).expect("lock storage dir");

    let output = run(&project, &["task", "edit", "1", "--title", "Renamed Title"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "edit should fail: {output:?}"
    );
    assert!(
        fs::symlink_metadata(&link)
            .expect("link meta")
            .file_type()
            .is_symlink(),
        "failed rename must restore the original link path"
    );
    assert_eq!(
        fs::read_link(&link).expect("link target"),
        PathBuf::from("../../storage/task-1.md")
    );
    assert!(
        fs::symlink_metadata(project.join("backlog/tasks/task-1 - Renamed-Title.md")).is_err(),
        "failed rename must not leave the renamed link behind"
    );
    assert_eq!(fs::read(&real).expect("target unchanged"), target_before);

    let mut restore = fs::metadata(&storage).expect("stat storage").permissions();
    restore.set_mode(0o755);
    fs::set_permissions(&storage, restore).expect("restore storage dir");
    let _ = fs::remove_dir_all(project);
}

#[test]
fn block_sequence_merge_supplying_owned_key_is_rejected() {
    let project = unique_project("merge-block-seq");
    let content = TASK_BASE
        .replace("title: Original\n", "")
        .replace(
            "dependencies: []",
            "dependencies: []\nbase: &base {title: MergeTitle}\ndefaults: &defaults {<<: *base}\n<<:\n  - *defaults",
        );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read block sequence merge task");
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(output.status.code(), Some(1));
    let error = stderr(&output);
    assert!(
        error.contains("Cannot save TASK-1: a preserved YAML merge supplies \"title\""),
        "{error}"
    );
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn block_sequence_merge_at_key_indentation_supplying_owned_key_is_rejected() {
    let project = unique_project("merge-block-seq-flush");
    let content = TASK_BASE
        .replace("title: Original\n", "")
        .replace(
            "dependencies: []",
            "dependencies: []\nbase: &base {title: MergeTitle}\ndefaults: &defaults {<<: *base}\n<<:\n- *defaults",
        );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read unindented block sequence merge task");
    let files = collect_files(&project);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains("Cannot save TASK-1: a preserved YAML merge supplies \"title\""),
        "{error}"
    );
    assert!(error.contains("No changes were applied."), "{error}");
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert_eq!(collect_files(&project), files);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn multiline_flow_sequence_merge_supplying_owned_key_is_rejected() {
    let project = unique_project("merge-flow-seq-multiline");
    let content = TASK_BASE
        .replace("title: Original\n", "")
        .replace(
            "dependencies: []",
            "dependencies: []\nbase: &base {title: MergeTitle}\ndefaults: &defaults {<<: *base}\n<<: [\n  *defaults\n]",
        );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read multiline flow merge task");
    let files = collect_files(&project);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains("Cannot save TASK-1: a preserved YAML merge supplies \"title\""),
        "{error}"
    );
    assert!(error.contains("No changes were applied."), "{error}");
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert_eq!(collect_files(&project), files);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn multiline_flow_mapping_anchor_supplying_owned_key_is_rejected() {
    let project = unique_project("merge-flow-map-multiline");
    let content = TASK_BASE.replace("title: Original\n", "").replace(
        "dependencies: []",
        "dependencies: []\ndefaults: &defaults {\n  title: MergeTitle\n  }\n<<: *defaults",
    );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read multiline flow mapping task");
    let files = collect_files(&project);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains("Cannot save TASK-1: a preserved YAML merge supplies \"title\""),
        "{error}"
    );
    assert!(error.contains("No changes were applied."), "{error}");
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert_eq!(collect_files(&project), files);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn title_rename_collision_with_existing_path_leaves_both_untouched() {
    let project = unique_project("title-collision");
    let original = write_task(&project, "task-1 - Original.md", TASK_BASE);
    let before = fs::read(&original).expect("read original task");
    let blocker = project.join("backlog/tasks/task-1 - Renamed-Title.md");
    fs::write(&blocker, "occupied by another writer").expect("write blocker");
    let blocker_before = fs::read(&blocker).expect("read blocker");
    let output = run(&project, &["task", "edit", "1", "--title", "Renamed Title"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains("another file already exists at that path"),
        "{error}"
    );
    assert_eq!(fs::read(&original).expect("original unchanged"), before);
    assert_eq!(
        fs::read(&blocker).expect("blocker unchanged"),
        blocker_before
    );
    let _ = fs::remove_dir_all(project);
}

#[test]
fn block_sequence_anchor_supplying_owned_key_is_rejected() {
    let project = unique_project("merge-seq-anchor");
    let content = TASK_BASE.replace("title: Original\n", "").replace(
        "dependencies: []",
        "dependencies: []\ndefaults: &defaults\n  - title: MergeTitle\n<<: *defaults",
    );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read sequence anchor task");
    let files = collect_files(&project);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains("Cannot save TASK-1: a preserved YAML merge supplies \"title\""),
        "{error}"
    );
    assert!(error.contains("No changes were applied."), "{error}");
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert_eq!(collect_files(&project), files);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn quoted_flow_key_escape_supplying_owned_key_is_rejected() {
    let project = unique_project("merge-quoted-escape");
    let content = TASK_BASE.replace("title: Original\n", "").replace(
        "dependencies: []",
        "dependencies: []\nbase: &base {\"ti\\u0074le\": MergeTitle}\n<<: *base",
    );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read quoted escape task");
    let files = collect_files(&project);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains("Cannot save TASK-1: a preserved YAML merge supplies \"title\""),
        "{error}"
    );
    assert!(error.contains("No changes were applied."), "{error}");
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert_eq!(collect_files(&project), files);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn quoted_block_key_escape_supplying_owned_key_is_rejected() {
    let project = unique_project("merge-quoted-block-escape");
    let content = TASK_BASE.replace("title: Original\n", "").replace(
        "dependencies: []",
        "dependencies: []\nbase: &base\n  \"ti\\u0074le\": MergeTitle\n<<: *base",
    );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read quoted block escape task");
    let files = collect_files(&project);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains("Cannot save TASK-1: a preserved YAML merge supplies \"title\""),
        "{error}"
    );
    assert!(error.contains("No changes were applied."), "{error}");
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert_eq!(collect_files(&project), files);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn explicit_yaml_key_supplying_owned_key_is_rejected_before_lock() {
    let project = unique_project("merge-explicit-key");
    let content = TASK_BASE.replace("title: Original\n", "").replace(
        "dependencies: []",
        "dependencies: []\nbase: &base\n  ? title\n  : MergeTitle\n<<: *base",
    );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read explicit key task");
    let files = collect_files(&project);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains(
            "Cannot save TASK-1: preserved frontmatter uses an explicit YAML key that cannot be preserved safely."
        ),
        "{error}"
    );
    assert!(error.contains("No changes were applied."), "{error}");
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert_eq!(collect_files(&project), files);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn tagged_flow_key_supplying_owned_key_is_rejected() {
    let project = unique_project("merge-tagged-key");
    let content = TASK_BASE.replace("title: Original\n", "").replace(
        "dependencies: []",
        "dependencies: []\nbase: &base { !!str title: MergeTitle }\n<<: *base",
    );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read tagged key task");
    let files = collect_files(&project);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains("Cannot save TASK-1: a preserved YAML merge supplies \"title\""),
        "{error}"
    );
    assert!(error.contains("No changes were applied."), "{error}");
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert_eq!(collect_files(&project), files);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn anchored_block_key_supplying_owned_key_is_rejected() {
    let project = unique_project("merge-anchored-key");
    let content = TASK_BASE.replace("title: Original\n", "").replace(
        "dependencies: []",
        "dependencies: []\nbase: &base\n  &key title: MergeTitle\n<<: *base",
    );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read anchored key task");
    let files = collect_files(&project);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains("Cannot save TASK-1: a preserved YAML merge supplies \"title\""),
        "{error}"
    );
    assert!(error.contains("No changes were applied."), "{error}");
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert_eq!(collect_files(&project), files);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn alias_mapping_key_is_rejected_before_lock() {
    let project = unique_project("merge-alias-key");
    let content = TASK_BASE
        .replace("title: Original\n", "")
        .replace(
            "dependencies: []",
            "dependencies: []\nkey_name: &keyname title\nbase: &base\n  *keyname: MergeTitle\n<<: *base",
        );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read alias key task");
    let files = collect_files(&project);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains(
            "Cannot save TASK-1: preserved frontmatter uses an ambiguous YAML mapping key that cannot be preserved safely."
        ),
        "{error}"
    );
    assert!(error.contains("No changes were applied."), "{error}");
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert_eq!(collect_files(&project), files);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn tagged_merge_key_supplying_owned_key_is_rejected() {
    let project = unique_project("merge-tagged-key");
    let content = TASK_BASE.replace("title: Original\n", "").replace(
        "dependencies: []",
        "dependencies: []\nbase: &base {title: MergeTitle}\n!!merge <<: *base",
    );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read tagged merge key task");
    let files = collect_files(&project);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains("Cannot save TASK-1: a preserved YAML merge supplies \"title\""),
        "{error}"
    );
    assert!(error.contains("No changes were applied."), "{error}");
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert_eq!(collect_files(&project), files);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn uri_tagged_merge_key_supplying_owned_key_is_rejected() {
    let project = unique_project("merge-uri-tag");
    let content = TASK_BASE.replace("title: Original\n", "").replace(
        "dependencies: []",
        "dependencies: []\nbase: &base {title: MergeTitle}\n!<tag:yaml.org,2002:merge> <<: *base",
    );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read uri tag merge task");
    let files = collect_files(&project);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains("Cannot save TASK-1: a preserved YAML merge supplies \"title\""),
        "{error}"
    );
    assert!(error.contains("No changes were applied."), "{error}");
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert_eq!(collect_files(&project), files);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn uri_tagged_flow_key_supplying_owned_key_is_rejected() {
    let project = unique_project("merge-uri-flow-tag");
    let content = TASK_BASE.replace("title: Original\n", "").replace(
        "dependencies: []",
        "dependencies: []\nbase: &base {!<tag:yaml.org,2002:str> title: MergeTitle}\n<<: *base",
    );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read uri flow tag task");
    let files = collect_files(&project);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains("Cannot save TASK-1: a preserved YAML merge supplies \"title\""),
        "{error}"
    );
    assert!(error.contains("No changes were applied."), "{error}");
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert_eq!(collect_files(&project), files);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn flow_sequence_alias_anchor_supplying_owned_key_is_rejected() {
    let project = unique_project("merge-flow-seq-anchor");
    let content = TASK_BASE
        .replace("title: Original\n", "")
        .replace(
            "dependencies: []",
            "dependencies: []\nbase: &base {title: MergeTitle}\ndefaults: &defaults [*base]\n<<: *defaults",
        );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let before = fs::read(&path).expect("read flow sequence anchor task");
    let files = collect_files(&project);
    let output = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {} stderr: {}",
        stdout(&output),
        stderr(&output)
    );
    let error = stderr(&output);
    assert!(
        error.contains("Cannot save TASK-1: a preserved YAML merge supplies \"title\""),
        "{error}"
    );
    assert!(error.contains("No changes were applied."), "{error}");
    assert_eq!(fs::read(&path).expect("unchanged"), before);
    assert_eq!(collect_files(&project), files);
    assert!(!project.join("backlog/.locks").exists());
    let _ = fs::remove_dir_all(project);
}

#[test]
fn concurrent_edits_with_the_same_expected_revision_never_lose_the_winner_update() {
    let project = unique_project("revision-race");
    let path = write_task(&project, "task-1 - Original.md", TASK_BASE);
    let revision = sha256_hex(&fs::read(&path).expect("read initial"));
    let mut children = Vec::new();
    for index in 0..8 {
        let label = format!("revision-{index}");
        let child = command(
            &project,
            &[
                "task",
                "edit",
                "1",
                "--expected-revision",
                &revision,
                "--add-label",
                &label,
            ],
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn expected revision edit");
        children.push((label, child));
    }
    let mut succeeded = Vec::new();
    for (label, child) in children {
        let output = child
            .wait_with_output()
            .expect("wait expected revision edit");
        if output.status.success() {
            succeeded.push(label);
        } else {
            assert_eq!(output.status.code(), Some(1), "unexpected exit");
            let error = stderr(&output);
            assert!(
                error.contains(
                    "Edit failed: TASK-1 is being modified by another process; retry if appropriate."
                ) || error.contains(
                    "Task TASK-1 has changed. Refresh and discard your edits before saving."
                ),
                "unexpected stale revision error: {error}"
            );
            assert!(
                error.contains("No changes were applied."),
                "stale revision error must be fail-closed: {error}"
            );
        }
    }
    assert_eq!(
        succeeded.len(),
        1,
        "exactly one writer with the same expected revision may commit"
    );
    let final_text = fs::read_to_string(&path).expect("read final");
    let parsed = parse_task(&final_text, Some(&path)).expect("parse final");
    assert_eq!(parsed.labels, succeeded);
    let _ = fs::remove_dir_all(project);
}

#[test]
fn dropping_a_lock_whose_directory_was_replaced_with_the_same_mtime_keeps_the_foreign_lock() {
    let project = unique_project("lock-identity");
    let path = write_task(&project, "task-1 - Original.md", TASK_BASE);
    let context = ProjectContext::open(&project).expect("open project");
    let guard = acquire_task_lock(&context, "TASK-1", &path).expect("acquire task lock");
    let lock_dir = project.join("backlog/.locks/task-task-1");
    let recorded = fs::metadata(&lock_dir)
        .expect("lock metadata")
        .modified()
        .expect("lock mtime");
    // Simulates stale reclaim and reacquisition that reproduces the recorded
    // mtime but uses a new directory inode.
    fs::remove_dir(&lock_dir).expect("reclaim stale lock");
    fs::create_dir(&lock_dir).expect("acquire foreign lock");
    fs::File::open(&lock_dir)
        .expect("open foreign lock")
        .set_modified(recorded)
        .expect("set foreign mtime");
    drop(guard);
    assert!(
        lock_dir.is_dir(),
        "a foreign lock with the same mtime must not be removed by the previous holder"
    );
    let after = fs::metadata(&lock_dir)
        .expect("foreign metadata")
        .modified()
        .expect("foreign mtime");
    assert_eq!(after, recorded, "foreign lock mtime must be untouched");
    let _ = fs::remove_dir_all(project);
}

const LABEL_CLEAR_CONFLICT_MSG: &str = "Cannot combine --clear-labels with --label, --add-label, or --remove-label. Use --clear-labels by itself, or --label a,b for the final full label set.";
const LABEL_REPLACE_CONFLICT_MSG: &str = "Cannot combine --label with --add-label or --remove-label. Use --label a,b for the final full label set, or use add/remove flags without --label.";

fn labelled_task() -> String {
    TASK_BASE.replace("labels: []", "labels: [alpha, beta]")
}

fn labels_of(path: &Path) -> Vec<String> {
    let text = fs::read_to_string(path).expect("read task");
    parse_task(&text, Some(path)).expect("parse task").labels
}

#[test]
fn label_edit_variants_distinguish_omission_empty_replace_add_remove_clear() {
    let cases: Vec<(&str, Vec<&str>, Vec<&str>)> = vec![
        (
            "omission-status",
            vec!["--status", "To Do"],
            vec!["alpha", "beta"],
        ),
        ("omission-none", vec![], vec!["alpha", "beta"]),
        ("empty-string", vec!["--label", ""], vec![]),
        ("empty-commas", vec!["--label", ","], vec![]),
        ("empty-inline", vec!["--label="], vec![]),
        (
            "replace",
            vec!["--label", "gamma,delta"],
            vec!["gamma", "delta"],
        ),
        (
            "replace-repeated",
            vec!["--label", "gamma", "--label", "delta"],
            vec!["gamma", "delta"],
        ),
        ("replace-short", vec!["-l", "gamma"], vec!["gamma"]),
        ("replace-inline", vec!["--label=gamma"], vec!["gamma"]),
        ("clear", vec!["--clear-labels"], vec![]),
        (
            "add",
            vec!["--add-label", "gamma"],
            vec!["alpha", "beta", "gamma"],
        ),
        (
            "add-repeated",
            vec!["--add-label", "gamma", "--add-label", "delta"],
            vec!["alpha", "beta", "gamma", "delta"],
        ),
        ("add-empty", vec!["--add-label", ""], vec!["alpha", "beta"]),
        ("remove", vec!["--remove-label", "alpha"], vec!["beta"]),
        (
            "remove-case-insensitive",
            vec!["--remove-label", "ALPHA"],
            vec!["beta"],
        ),
        (
            "remove-empty",
            vec!["--remove-label", ""],
            vec!["alpha", "beta"],
        ),
        (
            "add-then-remove",
            vec!["--add-label", "gamma", "--remove-label", "alpha"],
            vec!["beta", "gamma"],
        ),
        (
            "remove-then-add",
            vec!["--remove-label", "alpha", "--add-label", "gamma"],
            vec!["beta", "gamma"],
        ),
        (
            "add-remove-same-existing",
            vec!["--add-label", "alpha", "--remove-label", "alpha"],
            vec!["beta"],
        ),
        (
            "remove-add-same-existing",
            vec!["--remove-label", "alpha", "--add-label", "alpha"],
            vec!["beta"],
        ),
        (
            "add-remove-same-new",
            vec!["--add-label", "gamma", "--remove-label", "gamma"],
            vec!["alpha", "beta"],
        ),
    ];
    for (name, extra, expected) in cases {
        let project = unique_project(&format!("labels-{name}"));
        let path = write_task(&project, "task-1 - Original.md", &labelled_task());
        let mut args = vec!["task", "edit", "1"];
        args.extend(extra.iter().copied());
        let output = run(&project, &args);
        assert!(
            output.status.success(),
            "{name}: stderr: {}",
            stderr(&output)
        );
        assert_eq!(
            labels_of(&path),
            expected
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>(),
            "{name}"
        );
        let _ = fs::remove_dir_all(project);
    }
}

#[test]
fn label_edit_incompatible_combinations_keep_diagnostic_and_leave_file_untouched() {
    let cases: Vec<(&str, Vec<&str>, &str)> = vec![
        (
            "clear-then-label",
            vec!["--clear-labels", "--label", "a"],
            LABEL_CLEAR_CONFLICT_MSG,
        ),
        (
            "label-then-clear",
            vec!["--label", "a", "--clear-labels"],
            LABEL_CLEAR_CONFLICT_MSG,
        ),
        (
            "clear-then-empty-label",
            vec!["--clear-labels", "--label", ""],
            LABEL_CLEAR_CONFLICT_MSG,
        ),
        (
            "clear-then-add",
            vec!["--clear-labels", "--add-label", "x"],
            LABEL_CLEAR_CONFLICT_MSG,
        ),
        (
            "add-then-clear",
            vec!["--add-label", "x", "--clear-labels"],
            LABEL_CLEAR_CONFLICT_MSG,
        ),
        (
            "clear-then-empty-add",
            vec!["--clear-labels", "--add-label", ""],
            LABEL_CLEAR_CONFLICT_MSG,
        ),
        (
            "clear-then-remove",
            vec!["--clear-labels", "--remove-label", "x"],
            LABEL_CLEAR_CONFLICT_MSG,
        ),
        (
            "clear-label-add",
            vec!["--clear-labels", "--label", "a", "--add-label", "b"],
            LABEL_CLEAR_CONFLICT_MSG,
        ),
        (
            "label-then-add",
            vec!["--label", "a", "--add-label", "b"],
            LABEL_REPLACE_CONFLICT_MSG,
        ),
        (
            "add-then-label",
            vec!["--add-label", "b", "--label", "a"],
            LABEL_REPLACE_CONFLICT_MSG,
        ),
        (
            "label-then-remove",
            vec!["--label", "a", "--remove-label", "b"],
            LABEL_REPLACE_CONFLICT_MSG,
        ),
        (
            "remove-then-label",
            vec!["--remove-label", "b", "--label", "a"],
            LABEL_REPLACE_CONFLICT_MSG,
        ),
        (
            "empty-label-then-add",
            vec!["--label", "", "--add-label", "b"],
            LABEL_REPLACE_CONFLICT_MSG,
        ),
        (
            "label-then-empty-add",
            vec!["--label", "a", "--add-label", ""],
            LABEL_REPLACE_CONFLICT_MSG,
        ),
        (
            "empty-label-empty-remove",
            vec!["--label", "", "--remove-label", ""],
            LABEL_REPLACE_CONFLICT_MSG,
        ),
    ];
    for (name, extra, diagnostic) in cases {
        let project = unique_project(&format!("labels-conflict-{name}"));
        let path = write_task(&project, "task-1 - Original.md", &labelled_task());
        let before = fs::read(&path).expect("read before");
        let before_files = collect_files(&project);
        let mut args = vec!["task", "edit", "1"];
        args.extend(extra.iter().copied());
        let output = run(&project, &args);
        assert_eq!(output.status.code(), Some(1), "{name}");
        let error = stderr(&output);
        assert!(error.contains(diagnostic), "{name}: {error}");
        assert!(
            error.contains("No changes were applied."),
            "{name}: {error}"
        );
        assert_eq!(fs::read(&path).expect("read after"), before, "{name}");
        assert_eq!(collect_files(&project), before_files, "{name}");
        let _ = fs::remove_dir_all(project);
    }
}

#[test]
fn label_edit_preserves_unrelated_markdown_byte_for_byte() {
    let project = unique_project("labels-preserve");
    let content = r#"---
id: TASK-1
title: Original
status: To Do
assignee:
  - '@alex'
created_date: '2026-01-01'
labels: [alpha, beta]
dependencies: []
# external approval
approval:
  origin:
    app: example-capture
  state: awaiting
  version: 1.10
  checks: [one, 'two']
values: [one, 'two'] # keep flow style
custom_note: keep-me
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Original body
<!-- SECTION:DESCRIPTION:END -->

## Extra Notes

Keep this section.
"#;
    let path = write_task(&project, "task-1 - Original.md", content);
    let output = run(&project, &["task", "edit", "1", "--add-label", "gamma"]);
    assert!(output.status.success(), "stderr: {}", stderr(&output));

    let text = fs::read_to_string(&path).expect("read edited task");
    let unknown = "# external approval\napproval:\n  origin:\n    app: example-capture\n  state: awaiting\n  version: 1.10\n  checks: [one, 'two']\nvalues: [one, 'two'] # keep flow style\ncustom_note: keep-me\n";
    assert!(
        text.contains(unknown),
        "unknown frontmatter must keep raw bytes: {text}"
    );
    let body = "\n## Description\n\n<!-- SECTION:DESCRIPTION:BEGIN -->\nOriginal body\n<!-- SECTION:DESCRIPTION:END -->\n\n## Extra Notes\n\nKeep this section.\n";
    assert!(
        text.contains(body),
        "untouched body must keep bytes: {text}"
    );

    let without_owned_label_lines = |source: &str| -> Vec<String> {
        let mut kept = Vec::new();
        let mut in_frontmatter = false;
        let mut in_labels_block = false;
        for line in source.lines() {
            if line == "---" {
                in_frontmatter = !in_frontmatter;
                in_labels_block = false;
                kept.push(line.to_string());
                continue;
            }
            if in_frontmatter && line.starts_with("labels:") {
                in_labels_block = true;
                continue;
            }
            if in_frontmatter && in_labels_block && line.starts_with("  - ") {
                continue;
            }
            in_labels_block = false;
            if in_frontmatter && line.starts_with("updated_date:") {
                continue;
            }
            kept.push(line.to_string());
        }
        kept
    };
    assert_eq!(
        without_owned_label_lines(&text),
        without_owned_label_lines(content),
        "every line outside the labels block must stay byte-identical: {text}"
    );

    let parsed = parse_task(&text, Some(&path)).expect("parse edited task");
    assert_eq!(parsed.labels, vec!["alpha", "beta", "gamma"]);
    assert_eq!(parsed.assignee, vec!["@alex"]);
    assert_eq!(parsed.status, "To Do");
    let _ = fs::remove_dir_all(project);
}

#[test]
fn label_edit_empty_replacement_applies_to_multiple_tasks_and_drafts() {
    let project = unique_project("labels-multi");
    let first = write_task(&project, "task-1 - Original.md", &labelled_task());
    let second = write_task(
        &project,
        "task-2 - Second.md",
        &labelled_task()
            .replace("id: TASK-1", "id: TASK-2")
            .replace("title: Original", "title: Second"),
    );
    let cleared = run(&project, &["task", "edit", "1", "2", "--label", ""]);
    assert!(cleared.status.success(), "stderr: {}", stderr(&cleared));
    assert!(labels_of(&first).is_empty(), "first task must be cleared");
    assert!(labels_of(&second).is_empty(), "second task must be cleared");

    let added = run(
        &project,
        &["task", "edit", "1", "2", "--add-label", "gamma"],
    );
    assert!(added.status.success(), "stderr: {}", stderr(&added));
    assert_eq!(labels_of(&first), vec!["gamma"]);
    assert_eq!(labels_of(&second), vec!["gamma"]);
    let _ = fs::remove_dir_all(project);

    let project = unique_project("labels-draft");
    fs::create_dir_all(project.join("backlog/drafts")).expect("create drafts dir");
    let draft_path = project.join("backlog/drafts/draft-1 - Draft One.md");
    fs::write(
        &draft_path,
        "---\nid: DRAFT-1\ntitle: Draft One\nstatus: Draft\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: [alpha, beta]\ndependencies: []\n---\n\n## Description\n\nDraft body.\n",
    )
    .expect("write draft fixture");
    let draft_before = fs::read(&draft_path).expect("read draft before");

    let conflict = run(
        &project,
        &["draft", "edit", "1", "--clear-labels", "--add-label", "x"],
    );
    assert_eq!(conflict.status.code(), Some(1));
    assert!(
        stderr(&conflict).contains(LABEL_CLEAR_CONFLICT_MSG),
        "{}",
        stderr(&conflict)
    );
    assert_eq!(
        fs::read(&draft_path).expect("read draft after"),
        draft_before
    );

    let emptied = run(&project, &["draft", "edit", "1", "--label", ""]);
    assert!(emptied.status.success(), "stderr: {}", stderr(&emptied));
    let renamed = project.join("backlog/drafts/draft-1 - Draft-One.md");
    assert!(
        renamed.is_file(),
        "draft save must rename to sanitized title"
    );
    let edited = fs::read_to_string(&renamed).expect("read edited draft");
    let parsed = parse_task(&edited, Some(&renamed)).expect("parse edited draft");
    assert_eq!(parsed.id, "DRAFT-1");
    assert!(parsed.labels.is_empty(), "draft labels must be cleared");
    let _ = fs::remove_dir_all(project);
}
