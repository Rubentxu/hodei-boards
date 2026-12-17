//! Integration tests for document management by ID and docs-relative path:
//! preserving writes, path validation, stable-identity locks, archived
//! boundaries and the explicit-root records port.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::locks::{content_record_lock_name, content_record_lock_path};
use hodei_boards_backlog::{
    DocumentCreateInput, DocumentStore, DocumentUpdateInput, ARCHIVED_DOCUMENT_NOTICE,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = r#"project_name: "Document Tests"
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

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-doc-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(root.join("backlog/docs")).expect("create docs dir");
    fs::create_dir_all(root.join("backlog/archive/docs")).expect("create archive docs dir");
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    root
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

const MANAGED_BASE: &str = r#"---
id: doc-1
title: Original
type: guide
created_date: '2025-01-01'
updated_date: '2025-01-02'
tags:
  - old
unknown_field: keep me
---
Original body
"#;

#[test]
fn managed_and_plain_file_documents_follow_the_contract_lifecycle() {
    let project = unique_project("lifecycle");
    let docs = project.join("backlog/docs");

    let created = run(
        &project,
        &[
            "doc",
            "create",
            "Getting Started",
            "-t",
            "guide",
            "-p",
            "guides/sub",
        ],
    );
    assert!(created.status.success(), "stderr: {}", stderr(&created));
    assert!(
        stdout(&created).contains("Created document doc-1"),
        "stdout: {}",
        stdout(&created)
    );
    let created_path = docs.join("guides/sub/doc-1 - Getting-Started.md");
    assert!(created_path.is_file());
    assert!(
        stdout(&created).contains("Path: backlog/docs/guides/sub/doc-1 - Getting-Started.md"),
        "stdout: {}",
        stdout(&created)
    );

    let updated = run(
        &project,
        &[
            "doc",
            "update",
            "doc-1",
            "--title",
            "New Title",
            "--content",
            "# New\n\nBody\n",
            "-t",
            "specification",
            "--tags",
            "alpha,beta",
        ],
    );
    assert!(updated.status.success(), "stderr: {}", stderr(&updated));
    let renamed = docs.join("guides/sub/doc-1 - New-Title.md");
    assert!(renamed.is_file());
    assert!(!created_path.exists());
    let stored = fs::read_to_string(&renamed).expect("read renamed");
    assert!(stored.contains("title: New Title"), "stored: {stored}");
    assert!(stored.contains("type: specification"), "stored: {stored}");
    assert!(stored.contains("- alpha\n  - beta"), "stored: {stored}");
    assert!(stored.contains("# New"), "stored: {stored}");

    // Plain Markdown files under docs are addressed with an explicit ./ selector.
    fs::create_dir_all(docs.join("notes")).expect("create notes dir");
    fs::write(
        docs.join("notes/Manual.md"),
        "---\ntitle: Manual\n---\n\n# Manual\n\nbody here\n",
    )
    .expect("write manual file");
    let listed = run(&project, &["doc", "list"]);
    assert!(listed.status.success(), "stderr: {}", stderr(&listed));
    assert!(
        stdout(&listed).contains("doc-1"),
        "stdout: {}",
        stdout(&listed)
    );
    assert!(
        stdout(&listed).contains("./notes/Manual.md"),
        "stdout: {}",
        stdout(&listed)
    );

    let file_update = run(
        &project,
        &[
            "doc",
            "update",
            "./notes/Manual.md",
            "--title",
            "Manual 2",
            "--content",
            "new body\n",
        ],
    );
    assert!(
        file_update.status.success(),
        "stderr: {}",
        stderr(&file_update)
    );
    let manual = fs::read_to_string(docs.join("notes/Manual.md")).expect("read manual");
    assert!(manual.contains("title: \"Manual 2\""), "manual: {manual}");
    assert!(manual.contains("new body"), "manual: {manual}");
    let refused = run(
        &project,
        &["doc", "update", "./notes/Manual.md", "--tags", "x"],
    );
    assert_eq!(refused.status.code(), Some(1));
    assert!(
        stderr(&refused).contains("Only the title and body of a Markdown file can be edited."),
        "stderr: {}",
        stderr(&refused)
    );

    let archived = run(&project, &["doc", "archive", "doc-1"]);
    assert!(archived.status.success(), "stderr: {}", stderr(&archived));
    assert!(project
        .join("backlog/archive/docs/guides/sub/doc-1 - New-Title.md")
        .is_file());
    assert!(!renamed.exists());
    let viewed = run(&project, &["doc", "view", "doc-1"]);
    assert!(viewed.status.success(), "stderr: {}", stderr(&viewed));
    assert!(
        stdout(&viewed).starts_with(ARCHIVED_DOCUMENT_NOTICE),
        "stdout: {}",
        stdout(&viewed)
    );
    let held = run(&project, &["doc", "update", "doc-1", "--title", "Blocked"]);
    assert_eq!(held.status.code(), Some(1));
    assert!(
        stderr(&held).contains("Archived documents are read-only."),
        "stderr: {}",
        stderr(&held)
    );

    let restored = run(&project, &["doc", "restore", "doc-1"]);
    assert!(restored.status.success(), "stderr: {}", stderr(&restored));
    assert!(renamed.is_file());
    assert!(run(&project, &["doc", "archive", "doc-1"]).status.success());
    let deleted = run(&project, &["doc", "delete", "doc-1"]);
    assert!(deleted.status.success(), "stderr: {}", stderr(&deleted));
    assert!(!project
        .join("backlog/archive/docs/guides/sub/doc-1 - New-Title.md")
        .exists());
    let missing = run(&project, &["doc", "view", "doc-1"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        stderr(&missing).contains("Document doc-1 not found."),
        "stderr: {}",
        stderr(&missing)
    );
    let _ = fs::remove_dir_all(&project);
}

#[test]
fn update_preserves_unknown_metadata_crlf_and_rejects_invalid_paths_before_writing() {
    let project = unique_project("preserve");
    let docs = project.join("backlog/docs");
    let managed = docs.join("doc-1 - Original.md");
    let crlf_line = |value: &str| format!("{value}\r\n");
    let source = [
        "---",
        "id: doc-1",
        "title: Original",
        "type: guide",
        "created_date: '2025-01-01'",
        "updated_date: '2025-01-02'",
        "tags:",
        "  - old",
        "unknown_stuff: 'keep'",
        "---",
        "",
        "Line one",
        "Line two",
        "",
    ]
    .into_iter()
    .map(crlf_line)
    .collect::<String>();
    fs::write(&managed, source.as_bytes()).expect("write managed");

    let updated = run(
        &project,
        &[
            "doc",
            "update",
            "doc-1",
            "--title",
            "CRLF Updated",
            "--tags",
            "new1,new2",
        ],
    );
    assert!(updated.status.success(), "stderr: {}", stderr(&updated));
    let renamed = docs.join("doc-1 - CRLF-Updated.md");
    assert!(renamed.is_file());
    assert!(!managed.exists());
    let bytes = fs::read(&renamed).expect("read renamed");
    let text = String::from_utf8(bytes).expect("utf8");
    assert!(text.contains("title: CRLF Updated"), "text: {text}");
    assert!(text.contains("  - new1\n  - new2\n"), "text: {text}");
    // Upstream keeps unknown raw frontmatter bytes and body line endings as read,
    // while owned fields are serialized with LF and a final newline is ensured.
    assert!(
        text.contains("unknown_stuff: 'keep'\r\n---\nLine one\r\nLine two\n"),
        "text: {text:?}"
    );

    let before = collect_files(&project);
    for invalid in ["../evil.md", "/tmp/evil.md", "a/../../evil.md"] {
        let refused = run(
            &project,
            &["doc", "create", "Evil", "-t", "guide", "-p", invalid],
        );
        assert_eq!(refused.status.code(), Some(1), "path: {invalid}");
        assert!(!stderr(&refused).is_empty(), "path: {invalid}");
    }
    let after = collect_files(&project);
    assert_eq!(before, after, "invalid paths must not write or leave files");
    assert!(
        !project.join("backlog/.locks/create").exists(),
        "invalid path must fail before taking the create lock"
    );
    let _ = fs::remove_dir_all(&project);
}

#[test]
fn record_lock_precedes_final_path_resolution() {
    let project = unique_project("locks");
    let docs = project.join("backlog/docs");
    let original = docs.join("doc-1 - Original.md");
    fs::write(&original, MANAGED_BASE).expect("write managed base");
    let locks = project.join("backlog/.locks");
    fs::create_dir_all(&locks).expect("create locks dir");

    let held_lock = locks.join("document-doc-1");
    assert_eq!(
        content_record_lock_path(&project.join("backlog"), "document", "doc-1"),
        held_lock
    );
    fs::create_dir(&held_lock).expect("hold lock");
    let blocked = run(&project, &["doc", "update", "doc-1", "--title", "Blocked"]);
    assert_eq!(blocked.status.code(), Some(1));
    assert!(
        stderr(&blocked).contains(
            "Edit failed: doc-1 is being modified by another process; retry if appropriate."
        ),
        "stderr: {}",
        stderr(&blocked)
    );
    assert_eq!(
        fs::read_to_string(&original).expect("read original"),
        MANAGED_BASE
    );
    fs::remove_dir(&held_lock).expect("release lock");

    // Another editor renamed the file without changing its stable ID; the edit
    // re-resolves the path under the ID lock and never recreates the old path.
    let externally_renamed = docs.join("nested/doc-1 - External-Rename.md");
    fs::create_dir_all(docs.join("nested")).expect("create nested dir");
    fs::rename(&original, &externally_renamed).expect("rename externally");
    let after_rename = run(
        &project,
        &["doc", "update", "doc-1", "--title", "After Rename"],
    );
    assert!(
        after_rename.status.success(),
        "stderr: {}",
        stderr(&after_rename)
    );
    assert!(!original.exists(), "old path must not be recreated");
    assert!(docs.join("nested/doc-1 - After-Rename.md").is_file());
    assert!(!externally_renamed.exists());

    // Ordinary file selectors are locked by their exact docs-relative path key.
    fs::create_dir_all(docs.join("notes")).expect("create notes dir");
    let manual = docs.join("notes/Manual.md");
    fs::write(&manual, "---\ntitle: Manual\n---\nBody\n").expect("write manual");
    let file_lock = locks.join(content_record_lock_name("document", "file:notes/Manual.md"));
    assert!(file_lock
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("document-")));
    fs::create_dir(&file_lock).expect("hold file lock");
    let blocked_file = run(
        &project,
        &["doc", "update", "./notes/Manual.md", "--title", "Blocked"],
    );
    assert_eq!(blocked_file.status.code(), Some(1));
    assert!(
        stderr(&blocked_file)
            .contains("Edit failed: file:notes/Manual.md is being modified by another process"),
        "stderr: {}",
        stderr(&blocked_file)
    );
    fs::remove_dir(&file_lock).expect("release file lock");
    let released = run(
        &project,
        &["doc", "update", "./notes/Manual.md", "--title", "Released"],
    );
    assert!(released.status.success(), "stderr: {}", stderr(&released));
    assert!(fs::read_to_string(&manual)
        .expect("read manual")
        .contains("Released"));
    let _ = fs::remove_dir_all(&project);
}

#[test]
fn document_store_accepts_explicit_roots_for_workspace_records() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-doc-explicit-root-{}-{nanos}-{counter}",
        std::process::id()
    ));
    let backlog_path = root.join("custom-board");
    fs::create_dir_all(backlog_path.join("docs")).expect("create custom docs");
    fs::create_dir_all(backlog_path.join("archive/docs")).expect("create custom archive");
    let store = DocumentStore::from_roots(&root, "custom-board", &backlog_path);

    let created = store
        .create_document(DocumentCreateInput {
            title: "Root Doc".to_string(),
            doc_type: Some("guide".to_string()),
            path: Some("sub".to_string()),
            ..DocumentCreateInput::default()
        })
        .expect("create with explicit roots");
    assert_eq!(created.id, "doc-1");
    assert_eq!(
        created.path, "sub/doc-1 - Root-Doc.md",
        "path is relative to the explicit backlog root"
    );
    assert!(backlog_path.join("docs/sub/doc-1 - Root-Doc.md").is_file());
    assert_eq!(
        store.content_record_project_path(&created),
        "custom-board/docs/sub/doc-1 - Root-Doc.md"
    );
    assert_eq!(
        content_record_lock_path(&backlog_path, "document", "doc-1"),
        backlog_path.join(".locks/document-doc-1")
    );

    let listed = store.list_documents().expect("list explicit root");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, "doc-1");
    let updated = store
        .update_document(DocumentUpdateInput {
            id: "doc-1".to_string(),
            title: Some("Root Renamed".to_string()),
            ..DocumentUpdateInput::default()
        })
        .expect("update explicit root");
    assert_eq!(updated.title, "Root Renamed");
    assert!(backlog_path
        .join("docs/sub/doc-1 - Root-Renamed.md")
        .is_file());
    // The explicit port must not initialize or depend on the default project folder.
    assert!(!root.join("backlog").exists());
    let _ = fs::remove_dir_all(&root);
}
