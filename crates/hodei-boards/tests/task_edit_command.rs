//! Integration tests for the shared task/draft edit command (HDB-117):
//! one argument-intent path drives both `task edit` and `draft edit`.
//! Sections, aliases and repeated criteria flags resolve identically
//! in both modes; conflicts and domain-owned failures leave the file
//! byte-identical; the expected revision guards each mode the same
//! way. Observable behaviour matches the pre-extraction CLI on commit
//! 6f2d2b8 (stdout, stderr, exit codes and resulting files).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::{parse_task, Task};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = r#"project_name: "Edit Command Tests"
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
definition_of_done:
  - "Tests pass"
"#;

const BODY: &str = r#"## Description

Intro paragraph.

## Acceptance Criteria
<!-- AC:BEGIN -->
- [ ] #1 first
- [x] #2 second
<!-- AC:END -->

## Definition of Done
<!-- DOD:BEGIN -->
- [ ] #1 tests
<!-- DOD:END -->

## Implementation Plan

<!-- SECTION:PLAN:BEGIN -->
Plan one
<!-- SECTION:PLAN:END -->

## Implementation Notes

<!-- SECTION:NOTES:BEGIN -->
Notes one
<!-- SECTION:NOTES:END -->

## Final Summary

<!-- SECTION:FINAL_SUMMARY:BEGIN -->
Summary one
<!-- SECTION:FINAL_SUMMARY:END -->
"#;

fn task_content() -> String {
    format!(
        "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: [alpha]\ndependencies: []\ncustom_field: keep-me\n---\n\n{BODY}"
    )
}

fn draft_content() -> String {
    format!(
        "---\nid: DRAFT-1\ntitle: Draft One\nstatus: Draft\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: [alpha]\ndependencies: []\ncustom_field: keep-me\n---\n\n{BODY}"
    )
}

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-edit-command-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(root.join("backlog/tasks")).expect("create tasks dir");
    fs::create_dir_all(root.join("backlog/drafts")).expect("create drafts dir");
    fs::create_dir_all(root.join("backlog/archive/tasks")).expect("create archive dir");
    fs::create_dir_all(root.join("backlog/archive/drafts")).expect("create archive drafts dir");
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    root
}

fn write_record(project: &Path, relative: &str, content: &str) -> PathBuf {
    let path = project.join(relative);
    fs::write(&path, content).expect("write fixture");
    path
}

fn run(project: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args);
    command.output().expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn parse_file(path: &Path) -> Task {
    let content = fs::read_to_string(path).expect("read record");
    parse_task(&content, Some(path)).expect("parse record")
}

/// Locates the single record file whose name starts with `prefix`.
/// A draft save renames the file after the sanitized title, so tests
/// must not assume the fixture path survives an edit.
fn find_record(project: &Path, dir: &str, prefix: &str) -> PathBuf {
    let mut found = fs::read_dir(project.join(dir))
        .expect("read record dir")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(prefix))
        })
        .collect::<Vec<_>>();
    assert_eq!(found.len(), 1, "expected one {prefix} record in {dir}");
    found.pop().expect("one record")
}

fn criteria(task: &Task) -> Vec<(String, bool)> {
    task.acceptance_criteria_items
        .iter()
        .map(|item| (item.text.clone(), item.checked))
        .collect()
}

/// The common table tail: sections via long flags and the `--desc`
/// alias, repeated `--ac`/`--check-ac`, repeated comments and a
/// repeated `--label` replacement.
const COMMON_TAIL: &[&str] = &[
    "-d",
    "via short",
    "--desc",
    "via alias wins",
    "--plan",
    "Plan v2",
    "--append-plan",
    "plan chunk",
    "--notes",
    "Notes v2",
    "--append-notes",
    "note chunk",
    "--final-summary",
    "Summary v2",
    "--append-final-summary",
    "summary chunk",
    "--ac",
    "third criterion",
    "--ac",
    "fourth criterion",
    "--check-ac",
    "1",
    "--check-ac",
    "3",
    "-l",
    "beta,gamma",
    "--label",
    "delta",
    "--comment",
    "first comment",
    "--comment",
    "second comment",
    "--comment-author",
    "me",
    "--priority",
    "high",
];

#[test]
fn common_table_sections_aliases_and_repeated_criteria_match_in_both_modes() {
    let project = unique_project("common");
    let task_path = write_record(
        &project,
        "backlog/tasks/task-1 - Original.md",
        &task_content(),
    );
    write_record(
        &project,
        "backlog/drafts/draft-1 - Draft One.md",
        &draft_content(),
    );

    let mut task_args = vec!["task", "edit", "TASK-1"];
    task_args.extend(COMMON_TAIL.iter().copied());
    let task_edit = run(&project, &task_args);
    assert!(
        task_edit.status.success(),
        "task edit failed: {}",
        stderr(&task_edit)
    );
    assert_eq!(stdout(&task_edit), "Updated task TASK-1\n");

    let mut draft_args = vec!["draft", "edit", "DRAFT-1"];
    draft_args.extend(COMMON_TAIL.iter().copied());
    let draft_edit = run(&project, &draft_args);
    assert!(
        draft_edit.status.success(),
        "draft edit failed: {}",
        stderr(&draft_edit)
    );
    assert_eq!(stdout(&draft_edit), "Updated draft DRAFT-1\n");

    let task = parse_file(&task_path);
    let draft_path = find_record(&project, "backlog/drafts", "draft-1");
    let draft = parse_file(&draft_path);

    // The alias that arrives last wins, identically in both modes.
    assert_eq!(task.description, "via alias wins");
    assert_eq!(draft.description, task.description);
    assert_eq!(draft.labels, task.labels);
    assert_eq!(task.labels, vec!["beta", "gamma", "delta"]);
    assert_eq!(draft.priority, task.priority);
    assert_eq!(task.priority.as_deref(), Some("high"));

    // Sections: replacement plus appended chunks land in both modes.
    for (label, value) in [
        ("plan", task.implementation_plan.clone()),
        ("notes", task.implementation_notes.clone()),
        ("final summary", task.final_summary.clone()),
    ] {
        assert!(
            value.as_deref().is_some_and(|text| text.contains("v2")),
            "{label} replacement missing: {value:?}"
        );
    }
    assert!(task
        .implementation_plan
        .as_deref()
        .unwrap()
        .contains("plan chunk"));
    assert_eq!(draft.implementation_plan, task.implementation_plan);
    assert_eq!(draft.implementation_notes, task.implementation_notes);
    assert_eq!(draft.final_summary, task.final_summary);

    // Repeated criteria: two additions in flag order, indexes 1 and 3
    // checked, the pre-checked second criterion untouched.
    let expected = vec![
        ("first".to_string(), true),
        ("second".to_string(), true),
        ("third criterion".to_string(), true),
        ("fourth criterion".to_string(), false),
    ];
    assert_eq!(criteria(&task), expected);
    assert_eq!(criteria(&draft), expected);

    // Repeated comments keep flag order; the author spelling survives.
    let task_raw = fs::read_to_string(&task_path).expect("read task");
    let draft_raw = fs::read_to_string(&draft_path).expect("read draft");
    for raw in [&task_raw, &draft_raw] {
        let first = raw.find("first comment").expect("first comment present");
        let second = raw.find("second comment").expect("second comment present");
        assert!(first < second, "comments out of order");
    }
    assert_eq!(task.comments.len(), 2);
    assert_eq!(draft.comments.len(), 2);

    // Untouched frontmatter survives in both modes.
    for raw in [&task_raw, &draft_raw] {
        assert!(raw.contains("custom_field: keep-me"), "unknown field lost");
    }
}

#[test]
fn expected_revision_guards_both_modes_and_leaves_files_untouched_on_mismatch() {
    let project = unique_project("revision");
    write_record(
        &project,
        "backlog/tasks/task-1 - Original.md",
        &task_content(),
    );
    write_record(
        &project,
        "backlog/drafts/draft-1 - Draft One.md",
        &draft_content(),
    );

    for (verb, id, dir, prefix) in [
        ("task", "TASK-1", "backlog/tasks", "task-1"),
        ("draft", "DRAFT-1", "backlog/drafts", "draft-1"),
    ] {
        let path = find_record(&project, dir, prefix);
        let revision = sha256_hex(&fs::read(&path).expect("read record"));
        let ok = run(
            &project,
            &[
                verb,
                "edit",
                id,
                "--priority",
                "low",
                "--expected-revision",
                &revision,
            ],
        );
        assert!(
            ok.status.success(),
            "correct revision rejected: {}",
            stderr(&ok)
        );

        // A successful draft save may rename the file; re-resolve.
        let path = find_record(&project, dir, prefix);
        let before = fs::read(&path).expect("read record");
        let stale = run(
            &project,
            &[
                verb,
                "edit",
                id,
                "--priority",
                "medium",
                "--expected-revision",
                "0000000000000000000000000000000000000000000000000000000000000000",
            ],
        );
        assert_eq!(stale.status.code(), Some(1));
        assert!(
            stderr(&stale).contains(&format!("Task {id} has changed.")),
            "unexpected stderr: {}",
            stderr(&stale)
        );
        assert!(stderr(&stale).contains("No changes were applied."));
        assert_eq!(fs::read(&path).expect("read record"), before);
    }
}

#[test]
fn conflicts_leave_both_files_byte_identical() {
    let project = unique_project("conflicts");
    let task_path = write_record(
        &project,
        "backlog/tasks/task-1 - Original.md",
        &task_content(),
    );
    let draft_path = write_record(
        &project,
        "backlog/drafts/draft-1 - Draft One.md",
        &draft_content(),
    );
    let task_before = fs::read(&task_path).expect("read task");
    let draft_before = fs::read(&draft_path).expect("read draft");

    for (verb, id) in [("task", "TASK-1"), ("draft", "DRAFT-1")] {
        let conflict = run(&project, &[verb, "edit", id, "--clear-ac", "--ac", "x"]);
        assert_eq!(conflict.status.code(), Some(1));
        assert_eq!(
            stderr(&conflict),
            "Cannot combine --clear-ac with --acceptance-criteria, --ac, --remove-ac, --check-ac, or --uncheck-ac. Use --clear-ac by itself.\nNo changes were applied.\n"
        );
        let labels = run(
            &project,
            &[verb, "edit", id, "--clear-labels", "--label", "beta"],
        );
        assert_eq!(labels.status.code(), Some(1));
        assert!(stderr(&labels).starts_with(
            "Cannot combine --clear-labels with --label, --add-label, or --remove-label."
        ));
    }
    assert_eq!(fs::read(&task_path).expect("read task"), task_before);
    assert_eq!(fs::read(&draft_path).expect("read draft"), draft_before);
}

#[test]
fn domain_decides_status_validity_not_the_cli() {
    let project = unique_project("status");
    let task_path = write_record(
        &project,
        "backlog/tasks/task-1 - Original.md",
        &task_content(),
    );
    let draft_path = write_record(
        &project,
        "backlog/drafts/draft-1 - Draft One.md",
        &draft_content(),
    );
    let task_before = fs::read(&task_path).expect("read task");
    let draft_before = fs::read(&draft_path).expect("read draft");

    // The CLI passes the status through; the domain rejects it with
    // its own configured vocabulary, different per mode.
    let bogus = run(&project, &["task", "edit", "TASK-1", "--status", "Bogus"]);
    assert_eq!(bogus.status.code(), Some(1));
    assert!(
        stderr(&bogus)
            .contains("Invalid status: Bogus. Valid statuses are: To Do, In Progress, Done"),
        "unexpected stderr: {}",
        stderr(&bogus)
    );
    let draft_status = run(
        &project,
        &["draft", "edit", "DRAFT-1", "--status", "In Progress"],
    );
    assert_eq!(draft_status.status.code(), Some(1));
    assert!(
        stderr(&draft_status).contains("Invalid status: In Progress. Valid statuses are: Draft"),
        "unexpected stderr: {}",
        stderr(&draft_status)
    );
    assert_eq!(fs::read(&task_path).expect("read task"), task_before);
    assert_eq!(fs::read(&draft_path).expect("read draft"), draft_before);

    // A configured transition still applies through the same path.
    let moved = run(
        &project,
        &["task", "edit", "TASK-1", "--status", "In Progress"],
    );
    assert!(moved.status.success(), "{}", stderr(&moved));
    assert_eq!(parse_file(&task_path).status, "In Progress");
    let kept = run(&project, &["draft", "edit", "DRAFT-1", "--status", "Draft"]);
    assert!(kept.status.success(), "{}", stderr(&kept));
    assert_eq!(parse_file(&draft_path).status, "Draft");
}

#[test]
fn plain_output_and_json_views_reflect_the_common_edit() {
    let project = unique_project("views");
    write_record(
        &project,
        "backlog/tasks/task-1 - Original.md",
        &task_content(),
    );
    write_record(
        &project,
        "backlog/drafts/draft-1 - Draft One.md",
        &draft_content(),
    );

    let task_plain = run(
        &project,
        &[
            "task",
            "edit",
            "TASK-1",
            "--plain",
            "--notes",
            "Notes v2",
            "--priority",
            "low",
        ],
    );
    assert!(task_plain.status.success(), "{}", stderr(&task_plain));
    assert!(stdout(&task_plain).contains("Notes v2"));
    let draft_plain = run(
        &project,
        &[
            "draft",
            "edit",
            "DRAFT-1",
            "--plain",
            "--notes",
            "Notes v2",
            "--priority",
            "low",
        ],
    );
    assert!(draft_plain.status.success(), "{}", stderr(&draft_plain));
    assert!(stdout(&draft_plain).contains("Notes v2"));

    let view = run(&project, &["task", "view", "TASK-1", "--json"]);
    assert!(view.status.success(), "{}", stderr(&view));
    let json = stdout(&view);
    assert!(json.contains("Notes v2"), "{json}");
    assert!(json.contains("\"priority\""), "{json}");
    assert!(
        json.contains("\"low\"") || json.contains("\"Low\""),
        "{json}"
    );

    let drafts = run(&project, &["draft", "list", "--json"]);
    assert!(drafts.status.success(), "{}", stderr(&drafts));
    let drafts_json = stdout(&drafts);
    assert!(drafts_json.contains("\"DRAFT-1\""), "{drafts_json}");
    assert!(drafts_json.contains("\"Draft\""), "{drafts_json}");
}

#[test]
fn out_of_range_index_keeps_committed_diagnostics_per_mode() {
    let project = unique_project("index");
    let task_path = write_record(
        &project,
        "backlog/tasks/task-1 - Original.md",
        &task_content(),
    );
    let draft_path = write_record(
        &project,
        "backlog/drafts/draft-1 - Draft One.md",
        &draft_content(),
    );
    let task_before = fs::read(&task_path).expect("read task");
    let draft_before = fs::read(&draft_path).expect("read draft");

    let task = run(&project, &["task", "edit", "TASK-1", "--check-ac", "99"]);
    assert_eq!(task.status.code(), Some(1));
    assert!(stderr(&task).contains("Acceptance criterion #99 not found. Available indexes: #1-#2."));
    assert!(
        stderr(&task).contains("Run 'backlog task view TASK-1 --plain' to inspect indexes"),
        "task hint missing: {}",
        stderr(&task)
    );

    // The draft single-edit branch reports the same domain failure
    // without the task-view hint, exactly as before the extraction.
    let draft = run(&project, &["draft", "edit", "DRAFT-1", "--check-ac", "99"]);
    assert_eq!(draft.status.code(), Some(1));
    assert!(
        stderr(&draft).contains("Acceptance criterion #99 not found. Available indexes: #1-#2.")
    );
    assert!(!stderr(&draft).contains("backlog task view"));
    assert!(stderr(&draft).contains("No changes were applied."));

    assert_eq!(fs::read(&task_path).expect("read task"), task_before);
    assert_eq!(fs::read(&draft_path).expect("read draft"), draft_before);
}

/// Rich record for the empty-versus-omission journey (HDB-179): every
/// list flag starts populated, so an empty replacement is observable
/// as a cleared list and an omission as a kept list.
fn rich_content(id: &str, status: &str, dependency: &str) -> String {
    format!(
        "---\nid: {id}\ntitle: Original\nstatus: {status}\nassignee: [amy]\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: [alpha]\ndependencies: [{dependency}]\nreferences:\n  - https://example.invalid/ref\ndocumentation:\n  - docs/old.md\nmodified_files:\n  - src/old.rs\n---\n\n## Description\n\nIntro paragraph.\n"
    )
}

#[test]
fn empty_flag_value_differs_from_omission_in_both_modes() {
    // (name, extra args, labels, assignee, refs, docs, modified, deps kept)
    let success_cases: &[(
        &str,
        &[&str],
        &[&str],
        &[&str],
        &[&str],
        &[&str],
        &[&str],
        bool,
    )] = &[
        (
            "omission",
            &["--priority", "low"],
            &["alpha"],
            &["amy"],
            &["https://example.invalid/ref"],
            &["docs/old.md"],
            &["src/old.rs"],
            true,
        ),
        (
            "label-empty",
            &["--label", ""],
            &[],
            &["amy"],
            &["https://example.invalid/ref"],
            &["docs/old.md"],
            &["src/old.rs"],
            true,
        ),
        (
            "label-inline-empty",
            &["--label="],
            &[],
            &["amy"],
            &["https://example.invalid/ref"],
            &["docs/old.md"],
            &["src/old.rs"],
            true,
        ),
        (
            "add-label-empty",
            &["--add-label", ""],
            &["alpha"],
            &["amy"],
            &["https://example.invalid/ref"],
            &["docs/old.md"],
            &["src/old.rs"],
            true,
        ),
        (
            "remove-label-empty",
            &["--remove-label", ""],
            &["alpha"],
            &["amy"],
            &["https://example.invalid/ref"],
            &["docs/old.md"],
            &["src/old.rs"],
            true,
        ),
        (
            "assignee-empty",
            &["--assignee", ""],
            &["alpha"],
            &[],
            &["https://example.invalid/ref"],
            &["docs/old.md"],
            &["src/old.rs"],
            true,
        ),
        (
            "depends-on-empty",
            &["--depends-on", ""],
            &["alpha"],
            &["amy"],
            &["https://example.invalid/ref"],
            &["docs/old.md"],
            &["src/old.rs"],
            false,
        ),
        (
            "ref-empty",
            &["--ref", ""],
            &["alpha"],
            &["amy"],
            &[],
            &["docs/old.md"],
            &["src/old.rs"],
            true,
        ),
        (
            "doc-empty",
            &["--doc", ""],
            &["alpha"],
            &["amy"],
            &["https://example.invalid/ref"],
            &[],
            &["src/old.rs"],
            true,
        ),
        (
            "modified-file-empty",
            &["--modified-file", ""],
            &["alpha"],
            &["amy"],
            &["https://example.invalid/ref"],
            &["docs/old.md"],
            &["src/old.rs"],
            true,
        ),
        (
            "label-repeated-empty-then-beta",
            &["--label", "", "--label", "beta"],
            &["beta"],
            &["amy"],
            &["https://example.invalid/ref"],
            &["docs/old.md"],
            &["src/old.rs"],
            true,
        ),
        (
            "label-repeated-beta-then-empty",
            &["--label", "beta", "--label", ""],
            &["beta"],
            &["amy"],
            &["https://example.invalid/ref"],
            &["docs/old.md"],
            &["src/old.rs"],
            true,
        ),
    ];
    for (name, extra, labels, assignee, refs, docs, modified, deps_kept) in success_cases {
        for (verb, id, status, dependency, dir, prefix) in [
            (
                "task",
                "TASK-1",
                "To Do",
                "TASK-9",
                "backlog/tasks",
                "task-1",
            ),
            (
                "draft",
                "DRAFT-1",
                "Draft",
                "DRAFT-9",
                "backlog/drafts",
                "draft-1",
            ),
        ] {
            let project = unique_project(&format!("empty-{name}-{verb}"));
            write_record(
                &project,
                &format!("{dir}/{prefix} - Original.md"),
                &rich_content(id, status, dependency),
            );
            let mut args = vec![verb, "edit", id];
            args.extend(extra.iter().copied());
            let output = run(&project, &args);
            assert!(
                output.status.success(),
                "{name} {verb}: stderr: {}",
                stderr(&output)
            );
            assert_eq!(
                stdout(&output),
                format!("Updated {verb} {id}\n"),
                "{name} {verb}"
            );
            let path = find_record(&project, dir, prefix);
            let record = parse_file(&path);
            assert_eq!(record.labels, *labels, "{name} {verb} labels");
            assert_eq!(record.assignee, *assignee, "{name} {verb} assignee");
            assert_eq!(record.references, *refs, "{name} {verb} references");
            assert_eq!(record.documentation, *docs, "{name} {verb} documentation");
            assert_eq!(record.modified_files, *modified, "{name} {verb} modified");
            let expected_deps: Vec<String> = if *deps_kept {
                vec![dependency.to_string()]
            } else {
                Vec::new()
            };
            assert_eq!(record.dependencies, expected_deps, "{name} {verb} deps");
            let _ = fs::remove_dir_all(project);
        }
    }

    // Presence, not the split result, decides label conflicts: an
    // empty `--label` still conflicts, and the record stays untouched.
    let conflict_cases: &[(&str, &[&str], &str)] = &[
        (
            "label-empty-clear",
            &["--label", "", "--clear-labels"],
            "Cannot combine --clear-labels with --label, --add-label, or --remove-label. Use --clear-labels by itself, or --label a,b for the final full label set.",
        ),
        (
            "label-empty-add-empty",
            &["--label", "", "--add-label", ""],
            "Cannot combine --label with --add-label or --remove-label. Use --label a,b for the final full label set, or use add/remove flags without --label.",
        ),
    ];
    for (name, extra, message) in conflict_cases {
        for (verb, id, status, dependency, dir, prefix) in [
            (
                "task",
                "TASK-1",
                "To Do",
                "TASK-9",
                "backlog/tasks",
                "task-1",
            ),
            (
                "draft",
                "DRAFT-1",
                "Draft",
                "DRAFT-9",
                "backlog/drafts",
                "draft-1",
            ),
        ] {
            let project = unique_project(&format!("empty-{name}-{verb}"));
            let path = write_record(
                &project,
                &format!("{dir}/{prefix} - Original.md"),
                &rich_content(id, status, dependency),
            );
            let before = fs::read(&path).expect("read record");
            let mut args = vec![verb, "edit", id];
            args.extend(extra.iter().copied());
            let output = run(&project, &args);
            assert_eq!(output.status.code(), Some(1), "{name} {verb}");
            assert_eq!(
                stderr(&output),
                format!("{message}\nNo changes were applied.\n"),
                "{name} {verb}"
            );
            assert_eq!(
                fs::read(&path).expect("read record"),
                before,
                "{name} {verb}"
            );
            let _ = fs::remove_dir_all(project);
        }
    }

    // Scalar empty values are distinct intentions too: they reach the
    // domain and fail there, in both modes, leaving files untouched.
    for (verb, id, status, dependency, dir, prefix) in [
        (
            "task",
            "TASK-1",
            "To Do",
            "TASK-9",
            "backlog/tasks",
            "task-1",
        ),
        (
            "draft",
            "DRAFT-1",
            "Draft",
            "DRAFT-9",
            "backlog/drafts",
            "draft-1",
        ),
    ] {
        let project = unique_project(&format!("empty-title-{verb}"));
        let path = write_record(
            &project,
            &format!("{dir}/{prefix} - Original.md"),
            &rich_content(id, status, dependency),
        );
        let before = fs::read(&path).expect("read record");
        let titled = run(&project, &[verb, "edit", id, "--title", ""]);
        assert_eq!(titled.status.code(), Some(1), "title-empty {verb}");
        assert!(
            stderr(&titled).contains("Title cannot be empty."),
            "title-empty {verb}: {}",
            stderr(&titled)
        );
        let stated = run(&project, &[verb, "edit", id, "--status", ""]);
        assert_eq!(stated.status.code(), Some(1), "status-empty {verb}");
        assert!(
            stderr(&stated).contains("Invalid status: ."),
            "status-empty {verb}: {}",
            stderr(&stated)
        );
        assert_eq!(fs::read(&path).expect("read record"), before, "{verb}");
        let _ = fs::remove_dir_all(project);
    }
}
