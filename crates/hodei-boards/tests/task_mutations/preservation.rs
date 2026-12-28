//! Tests for preserving untouched Markdown and frontmatter bytes, and for
//! rejecting YAML anchors, aliases and merges that would break preserved
//! frontmatter.

use super::*;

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
