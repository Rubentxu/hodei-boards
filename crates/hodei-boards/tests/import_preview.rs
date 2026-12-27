//! Journey test for the HDB-96 import preview through the public
//! backlog crate API: a temporary home-shaped tree is inventoried
//! read-only, the report is deterministic, and a later edit is
//! rejected as stale. The real `hodei-boards-home` rehearsal is
//! manual evidence only and never a dependency of this test.

use std::fs;
use std::path::{Path, PathBuf};

use hodei_boards_backlog::{
    ensure_import_preview_current, preview_import, ImportAssignment, ImportElementKind,
    ImportPreviewError, IMPORT_PREVIEW_SCHEMA_VERSION,
};

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hodei-boards-import-preview-test-{}-{tag}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    fs::write(&path, content).expect("write fixture");
}

fn task(id: &str, title: &str, dependencies: &[&str]) -> String {
    let deps = if dependencies.is_empty() {
        "dependencies: []\n".to_string()
    } else {
        let mut text = String::from("dependencies:\n");
        for dependency in dependencies {
            text.push_str(&format!("  - {dependency}\n"));
        }
        text
    };
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n{deps}priority: medium\nordinal: 1\n---\n\n## Description\n\n{title} body.\n"
    )
}

#[test]
fn public_preview_pins_revision_deterministically_and_rejects_stale_source() {
    let root = scratch("journey");
    write(
        &root,
        "backlog/config.yml",
        "project_name: Home\nstatuses: [To Do, Done]\ntask_prefix: HDB\n",
    );
    write(
        &root,
        "backlog/tasks/hdb-1 - One.md",
        &task("HDB-1", "One", &["HDB-2", "HDB-9"]),
    );
    write(
        &root,
        "backlog/tasks/hdb-2 - Two.md",
        &task("HDB-2", "Two", &[]),
    );
    write(&root, "scripts/check.sh", "#!/bin/sh\nexit 99\n");
    write(&root, ".env", "IMPORT_PREVIEW_SECRET=do-not-print\n");
    let before: Vec<u8> = fs::read(root.join("backlog/tasks/hdb-1 - One.md")).expect("read task");

    let preview = preview_import(&root, None).expect("preview");
    assert_eq!(preview.schema_version, IMPORT_PREVIEW_SCHEMA_VERSION);
    assert_eq!(
        fs::read(root.join("backlog/tasks/hdb-1 - One.md")).expect("read task"),
        before,
        "preview is read-only"
    );
    let kinds: Vec<(String, ImportElementKind)> = preview
        .elements
        .iter()
        .map(|element| (element.path.clone(), element.kind))
        .collect();
    assert!(kinds.contains(&("scripts/check.sh".to_string(), ImportElementKind::Script)));
    assert!(kinds.contains(&(
        "backlog/tasks/hdb-1 - One.md".to_string(),
        ImportElementKind::Task
    )));
    assert!(preview.elements.iter().any(|element| {
        element.path == ".env" && element.assignment == ImportAssignment::PrivateReference
    }));
    assert!(
        preview
            .broken_links
            .iter()
            .any(|link| link.target == "HDB-9"),
        "{:?}",
        preview.broken_links
    );
    let json = preview.to_json();
    assert_eq!(json["schemaVersion"], IMPORT_PREVIEW_SCHEMA_VERSION);
    assert_eq!(json["fingerprint"], preview.fingerprint);
    assert!(
        !preview.render_json().contains("do-not-print"),
        "private content must not enter the report"
    );

    let repeated = preview_import(&root, None).expect("repeat preview");
    assert_eq!(repeated.render_json(), preview.render_json());
    ensure_import_preview_current(&preview, &root, None).expect("still current");

    write(
        &root,
        "backlog/tasks/hdb-2 - Two.md",
        &task("HDB-2", "Two edited", &[]),
    );
    let error = ensure_import_preview_current(&preview, &root, None)
        .expect_err("edited source must be rejected");
    assert!(
        matches!(error, ImportPreviewError::Stale { .. }),
        "{error:?}"
    );
    let _ = fs::remove_dir_all(&root);
}
