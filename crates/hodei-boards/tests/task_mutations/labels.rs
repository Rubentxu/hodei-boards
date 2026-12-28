//! Tests for label editing on tasks and drafts: variants, conflicts,
//! byte preservation and empty replacement across multiple tasks.

use super::*;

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
