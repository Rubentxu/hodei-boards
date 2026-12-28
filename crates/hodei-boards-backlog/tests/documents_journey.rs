//! HDB-164 (S20) characterization of the document surface (`documents`):
//! the file-selector traversal and the archive/restore round-trip through
//! the public `DocumentStore` API. This file pins, before `documents.rs`
//! is split into private submodules (locator, parse, render, lifecycle),
//! the visible order of listings, selector resolution per kind, the
//! typed errors and their rendered text, and the filesystem effects of
//! archiving and restoring. The refactor must keep every assertion here
//! green unchanged.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::documents::{
    document_id_key, document_ids_equal, document_selector,
    get_document_sub_path_from_relative_path, is_document_file_selector, normalize_document_id,
    normalize_document_relative_path, normalize_document_sub_path, Document, DocumentCreateInput,
    DocumentError, DocumentKind, DocumentSelectorKind, DocumentStore, DocumentUpdateInput,
    ARCHIVED_DOCUMENT_NOTICE,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_root(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-documents-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(root.join("backlog/docs")).expect("create docs dir");
    fs::create_dir_all(root.join("backlog/archive/docs")).expect("create archive docs dir");
    fs::create_dir_all(root.join("backlog/tasks")).expect("create tasks dir");
    root
}

fn store(root: &Path) -> DocumentStore {
    DocumentStore::from_roots(root, "backlog", &root.join("backlog"))
}

fn write(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().expect("parent")).expect("create parent dirs");
    fs::write(&path, content).expect("write fixture");
}

/// (kind, id, path, title, raw_content, archived) per document, in list order.
fn snapshot(documents: &[Document]) -> Vec<(String, String, String, String, String, bool)> {
    documents
        .iter()
        .map(|document| {
            (
                format!("{:?}", document.kind),
                document.id.clone(),
                document.path.clone(),
                document.title.clone(),
                document.raw_content.clone(),
                document.archived,
            )
        })
        .collect()
}

fn task_documenting(id: &str, title: &str, entry: &str) -> String {
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\ndocumentation:\n  - {entry}\npriority: medium\nordinal: 1\n---\n\n## Description\n\n{title} body.\n"
    )
}

#[test]
fn documents_file_selector_and_restore_journey() {
    let root = unique_root("journey");
    let store = store(&root);
    let backlog = root.join("backlog");

    assert!(store.list_documents().expect("list").is_empty());
    assert_eq!(
        store.get_document("doc-1", None).expect("missing lookup"),
        None
    );

    // One heading-only ordinary file in a subfolder. The plain file
    // whose name collides with the first managed ID spelling is
    // written after the managed creation below, so allocation sees an
    // empty managed namespace and assigns doc-1.
    write(
        &root,
        "backlog/docs/guide/intro.md",
        "# Intro Heading\n\nPlain body\n",
    );

    let created = store
        .create_document(DocumentCreateInput {
            title: "Getting Started".to_string(),
            content: Some("Hello body\n".to_string()),
            doc_type: Some("guide".to_string()),
            path: Some("guide".to_string()),
            tags: Some(vec!["intro".to_string()]),
        })
        .expect("create managed document");
    assert_eq!(created.kind, DocumentKind::Managed);
    assert_eq!(created.id, "doc-1");
    assert_eq!(created.path, "guide/doc-1 - Getting-Started.md");
    assert_eq!(created.doc_type, "guide");
    assert_eq!(created.tags, vec!["intro".to_string()]);
    assert_false_archived(&created);
    assert_eq!(
        store.display_path(&created),
        "backlog/docs/guide/doc-1 - Getting-Started.md"
    );
    write(&root, "backlog/docs/doc-1.md", "# Plain Doc One\n");

    // Listing order follows title, then path; selectors render managed
    // IDs bare and file paths with the ./ qualifier.
    let listed = store.list_documents().expect("list after create");
    let selectors: Vec<String> = listed.iter().map(document_selector).collect();
    assert_eq!(
        selectors,
        vec![
            "doc-1".to_string(),
            "./guide/intro.md".to_string(),
            "./doc-1.md".to_string()
        ]
    );

    // Selector resolution across namespaces.
    let managed = store
        .get_document("doc-1", None)
        .expect("managed lookup")
        .expect("managed resolves");
    assert_eq!(managed.kind, DocumentKind::Managed);
    let managed_ci = store
        .get_document("DOC-1", Some(DocumentSelectorKind::Managed))
        .expect("managed lookup ci")
        .expect("managed resolves case-insensitively");
    assert_eq!(managed_ci.id, "doc-1");

    for selector in ["./guide/intro.md", "guide/intro.md"] {
        let file = store
            .get_document(selector, None)
            .expect("file lookup")
            .unwrap_or_else(|| panic!("{selector} resolves to the ordinary file"));
        assert_eq!(file.kind, DocumentKind::File, "{selector}");
        assert_eq!(file.id, "", "{selector}");
        assert_eq!(file.path, "guide/intro.md", "{selector}");
        assert_eq!(file.title, "Intro Heading", "{selector}");
    }
    let file_explicit = store
        .get_document("guide/intro.md", Some(DocumentSelectorKind::File))
        .expect("explicit file lookup")
        .expect("explicit file resolves");
    assert_eq!(file_explicit.kind, DocumentKind::File);
    // The managed namespace never resolves ordinary files, and an
    // explicit File kind does not strip the ./ qualifier.
    assert_eq!(
        store
            .get_document("guide/intro.md", Some(DocumentSelectorKind::Managed))
            .expect("managed namespace lookup"),
        None
    );
    assert_eq!(
        store
            .get_document("./doc-1.md", Some(DocumentSelectorKind::Managed))
            .expect("managed namespace lookup for plain file"),
        None
    );
    assert_eq!(
        store
            .get_document("./guide/intro.md", Some(DocumentSelectorKind::File))
            .expect("qualified explicit file lookup"),
        None
    );
    // A leading ./ forces the ordinary file even when a managed ID
    // shares the spelling.
    let plain = store
        .get_document("./doc-1.md", None)
        .expect("qualified plain lookup")
        .expect("qualified selector forces the file");
    assert_eq!(plain.kind, DocumentKind::File);
    assert_eq!(plain.path, "doc-1.md");
    assert_eq!(
        store
            .get_document("missing.md", None)
            .expect("missing file"),
        None
    );
    assert_eq!(store.get_document("nope", None).expect("missing id"), None);

    // Editing an ordinary file through its selector only allows title
    // and body; managed-only fields are refused before any write.
    let refused = store
        .update_document(DocumentUpdateInput {
            id: "./guide/intro.md".to_string(),
            tags: Some(vec!["x".to_string()]),
            ..DocumentUpdateInput::default()
        })
        .expect_err("managed fields on a file are refused");
    assert_eq!(
        refused,
        DocumentError::Validation(
            "Only the title and body of a Markdown file can be edited.".to_string()
        )
    );
    let renamed = store
        .update_document(DocumentUpdateInput {
            id: "./guide/intro.md".to_string(),
            title: Some("Renamed Intro".to_string()),
            content: Some("# Renamed Intro\n\nNew body\n".to_string()),
            ..DocumentUpdateInput::default()
        })
        .expect("rename ordinary file");
    assert_eq!(renamed.kind, DocumentKind::File);
    assert_eq!(renamed.title, "Renamed Intro");
    let on_disk = fs::read_to_string(backlog.join("docs/guide/intro.md")).expect("read back");
    assert!(
        on_disk.contains("New body"),
        "file body rewritten: {on_disk}"
    );

    // Tasks documenting the active path are reported when archiving;
    // tasks documenting the archived path are reported when restoring.
    let active_project_path = "backlog/docs/guide/doc-1 - Getting-Started.md";
    let archived_project_path = "backlog/archive/docs/guide/doc-1 - Getting-Started.md";
    write(
        &root,
        "backlog/tasks/hdb-1 - Alpha.md",
        &task_documenting("HDB-1", "Alpha", active_project_path),
    );
    write(
        &root,
        "backlog/tasks/hdb-2 - Beta.md",
        &task_documenting("HDB-2", "Beta", archived_project_path),
    );

    let before_archive = snapshot(&store.list_documents().expect("list before archive"));

    let change = store
        .archive_document("doc-1")
        .expect("archive managed")
        .expect("archive reports a change");
    assert_eq!(change.id, "doc-1");
    assert_eq!(change.listed_as_documenting_by, vec!["HDB-1".to_string()]);
    assert!(!backlog
        .join("docs/guide/doc-1 - Getting-Started.md")
        .exists());
    assert!(backlog
        .join("archive/docs/guide/doc-1 - Getting-Started.md")
        .exists());

    let active_after = store.list_documents().expect("active after archive");
    assert!(
        active_after.iter().all(|document| document.id != "doc-1"),
        "archived document leaves the active listing"
    );
    let archived = store.list_archived_documents().expect("archived listing");
    assert_eq!(archived.len(), 1);
    assert!(archived[0].archived);
    assert_eq!(archived[0].path, "guide/doc-1 - Getting-Started.md");

    let resolved_archived = store
        .get_document("doc-1", Some(DocumentSelectorKind::Managed))
        .expect("archived lookup")
        .expect("archived managed still resolves");
    assert!(resolved_archived.archived);
    let view = store.view_text(&resolved_archived).expect("archived view");
    assert!(
        view.starts_with(&format!("{ARCHIVED_DOCUMENT_NOTICE}\n\n")),
        "archived view is prefixed: {view}"
    );
    assert!(view.contains("Hello body"), "archived view keeps source");

    let archived_edit = store
        .update_document(DocumentUpdateInput {
            id: "doc-1".to_string(),
            content: Some("Nope\n".to_string()),
            ..DocumentUpdateInput::default()
        })
        .expect_err("archived documents are read-only");
    assert_eq!(
        archived_edit,
        DocumentError::Archived {
            id: "doc-1".to_string()
        }
    );
    assert_eq!(
        archived_edit.to_string(),
        "Document doc-1 is archived. Archived documents are read-only. Restore it first: backlog doc restore doc-1"
    );
    let double_archive = store
        .archive_document("doc-1")
        .expect_err("second archive refused");
    assert_eq!(
        double_archive,
        DocumentError::Archived {
            id: "doc-1".to_string()
        }
    );

    let restored = store
        .restore_document("doc-1")
        .expect("restore managed")
        .expect("restore reports a change");
    assert_eq!(restored.id, "doc-1");
    assert_eq!(restored.listed_as_documenting_by, vec!["HDB-2".to_string()]);
    assert!(backlog
        .join("docs/guide/doc-1 - Getting-Started.md")
        .exists());
    assert!(!backlog
        .join("archive/docs/guide/doc-1 - Getting-Started.md")
        .exists());

    // Restoring reproduces the pre-archive active listing exactly.
    let after_restore = snapshot(&store.list_documents().expect("list after restore"));
    assert_eq!(after_restore, before_archive);

    let double_restore = store
        .restore_document("doc-1")
        .expect_err("second restore refused");
    assert_eq!(
        double_restore,
        DocumentError::NotArchived {
            id: "doc-1".to_string(),
            operation: "restore"
        }
    );
    assert_eq!(
        double_restore.to_string(),
        "Document doc-1 is not archived, so there is nothing to restore."
    );

    // Delete needs the archived state; afterwards the ID resolves to
    // nothing and restore reports no change instead of an error.
    let early_delete = store
        .delete_document("doc-1")
        .expect_err("delete of an active document refused");
    assert_eq!(
        early_delete,
        DocumentError::NotArchived {
            id: "doc-1".to_string(),
            operation: "delete"
        }
    );
    assert_eq!(
        early_delete.to_string(),
        "Document doc-1 is not archived. A document must be archived before it can be deleted."
    );
    store.archive_document("doc-1").expect("re-archive");
    let deleted = store
        .delete_document("doc-1")
        .expect("delete archived")
        .expect("delete reports a change");
    assert_eq!(deleted.id, "doc-1");
    assert_eq!(
        store
            .get_document("doc-1", Some(DocumentSelectorKind::Managed))
            .expect("deleted lookup"),
        None
    );
    assert_eq!(
        store
            .restore_document("doc-1")
            .expect("restore after delete"),
        None
    );

    let _ = fs::remove_dir_all(&root);
}

fn assert_false_archived(document: &Document) {
    assert!(!document.archived);
}

#[test]
fn documents_ambiguous_id_selector_journey() {
    let root = unique_root("ambiguous");
    let store = store(&root);
    for (folder, title) in [("a", "One"), ("b", "Two")] {
        write(
            &root,
            &format!("backlog/docs/{folder}/doc-9 - {title}.md"),
            &format!(
                "---\nid: doc-9\ntitle: {title}\ntype: other\ncreated_date: '2026-01-01'\n---\nBody {title}\n"
            ),
        );
    }

    let expected_candidates = vec![
        "backlog/docs/a/doc-9 - One.md".to_string(),
        "backlog/docs/b/doc-9 - Two.md".to_string(),
    ];
    let error = store
        .get_document("doc-9", Some(DocumentSelectorKind::Managed))
        .expect_err("two files claiming one ID fail closed");
    assert_eq!(
        error,
        DocumentError::Ambiguous {
            id: "doc-9".to_string(),
            candidates: expected_candidates.clone(),
        }
    );
    assert_eq!(
        error.to_string(),
        format!(
            "Document ID doc-9 is ambiguous; 2 files match:\n  - {}\n  - {}\nRun 'backlog doctor' to review the conflicting files.",
            expected_candidates[0], expected_candidates[1]
        )
    );
    // The unqualified lookup hits the same ambiguity before reaching
    // the file branch, and archiving fails closed the same way.
    assert!(matches!(
        store.get_document("doc-9", None),
        Err(DocumentError::Ambiguous { .. })
    ));
    assert!(matches!(
        store.archive_document("doc-9"),
        Err(DocumentError::Ambiguous { .. })
    ));
    // A qualified file selector never returns a managed record, even
    // when the path names one of the conflicting files.
    assert_eq!(
        store
            .get_document("./a/doc-9 - One.md", None)
            .expect("qualified lookup"),
        None
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn documents_selector_and_path_helpers() {
    assert_eq!(normalize_document_id("7"), "doc-7");
    assert_eq!(normalize_document_id("doc-7"), "doc-7");
    assert_eq!(normalize_document_id("DOC-7"), "doc-7");
    assert_eq!(document_id_key(""), None);
    assert_eq!(document_id_key("doc-007"), Some("doc-7".to_string()));
    assert_eq!(document_id_key("abc"), Some("doc-abc".to_string()));
    assert!(document_ids_equal("doc-007", "7"));
    assert!(document_ids_equal("DOC-7", "doc-7"));
    assert!(!document_ids_equal("doc-7", "doc-8"));
    assert!(!document_ids_equal("", "doc-7"));

    assert!(is_document_file_selector("guide/intro.md"));
    assert!(is_document_file_selector("guide/intro.MD"));
    assert!(!is_document_file_selector("./guide/intro.md"));
    assert!(!is_document_file_selector("../intro.md"));
    assert!(!is_document_file_selector("guide//intro.md"));
    assert!(!is_document_file_selector("guide/intro.txt"));
    assert!(!is_document_file_selector(""));

    assert_eq!(
        normalize_document_sub_path(Some("guide//sub/")).expect("collapse"),
        "guide/sub"
    );
    assert_eq!(normalize_document_sub_path(Some(".")).expect("dot"), "");
    assert_eq!(normalize_document_sub_path(None).expect("none"), "");
    assert_eq!(
        normalize_document_sub_path(Some("/abs")).expect_err("absolute refused"),
        DocumentError::Validation(
            "Document path must be relative to the docs directory.".to_string()
        )
    );
    assert_eq!(
        normalize_document_sub_path(Some("../x")).expect_err("traversal refused"),
        DocumentError::Validation("Document path cannot include traversal segments.".to_string())
    );
    assert_eq!(
        normalize_document_relative_path("").expect_err("empty refused"),
        DocumentError::Validation("Document path cannot be empty.".to_string())
    );
    assert_eq!(
        get_document_sub_path_from_relative_path("guide/intro.md").expect("sub path"),
        "guide"
    );
    assert_eq!(
        get_document_sub_path_from_relative_path("intro.md").expect("root file"),
        ""
    );
}
