//! Integration tests for HDB-252 (S26): scoped preferences, history/compensation
//! separation, reversible migration, and privacy-preserving browser export parity.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use hodei_boards::browser_export::{
    export_authorized_view, ChangeKind, Density, PreferenceScope, PreferenceSession,
    PreferenceStore, Sections, Theme, ViewPreferences, CURRENT_SCHEMA_VERSION,
    EXPORT_MANIFEST_VERSION, LEGACY_SCHEMA_VERSION,
};
use hodei_boards_backlog::project::ProjectContext;
use serde_json::{json, Value};

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hdb252-integration-{}-{tag}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

fn make_project(root: &Path) {
    fs::create_dir_all(root.join("backlog/tasks")).expect("tasks dir");
    fs::create_dir_all(root.join("backlog/drafts")).expect("drafts dir");
    fs::create_dir_all(root.join("backlog/docs")).expect("docs dir");
    fs::create_dir_all(root.join("backlog/decisions")).expect("decisions dir");
    fs::create_dir_all(root.join("backlog/milestones")).expect("milestones dir");
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: StudioTest\ndefault_status: To Do\nstatuses: [To Do, In Progress, Done]\nlabels: []\ndate_format: yyyy-mm-dd\nmax_column_width: 20\ntask_prefix: task\n",
    )
    .expect("config.yml");
    fs::write(
        root.join("backlog/tasks/task-1 - Public task.md"),
        "---\nid: task-1\ntitle: Public task\nstatus: To Do\n---\n\nVisible task body.\n",
    )
    .expect("task-1");
    fs::write(
        root.join("backlog/tasks/task-2 - Draft task.md"),
        "---\nid: task-2\ntitle: Secret unconfirmed draft\nstatus: Draft\n---\n\nShould not export.\n",
    )
    .expect("task-2");
}

fn extract_embedded_snapshot(html: &str) -> Value {
    let marker = "id=\"backlog-snapshot\">";
    let start = html.find(marker).expect("snapshot script tag") + marker.len();
    let end = html[start..].find("</script>").expect("closing script tag") + start;
    let raw = html[start..end].replace("<\\/script", "</script");
    serde_json::from_str(&raw).expect("parse embedded snapshot JSON")
}

#[test]
fn ac1_preferences_survive_restart_only_in_scope_and_match_browser_export() {
    let root = scratch("ac1-parity");
    let project_dir = root.join("project");
    let prefs_dir = root.join("prefs");
    let export_dir = project_dir.join("out-site");
    make_project(&project_dir);

    let scope = PreferenceScope::new("alice", "https://studio.local", "StudioTest").unwrap();
    let foreign_account =
        PreferenceScope::new("bob", "https://studio.local", "StudioTest").unwrap();
    let foreign_origin =
        PreferenceScope::new("alice", "https://other.local", "StudioTest").unwrap();
    let foreign_project =
        PreferenceScope::new("alice", "https://studio.local", "OtherProject").unwrap();

    // Persist preferences for `scope` and verify backlog file is untouched.
    let task_path = project_dir.join("backlog/tasks/task-1 - Public task.md");
    let task_mtime_before = fs::metadata(&task_path).unwrap().modified().unwrap();
    {
        let store = PreferenceStore::new(&prefs_dir);
        let prefs = ViewPreferences {
            theme: Theme::Dark,
            density: Density::Compact,
            location: "/board?token=leaky-token".to_string(),
        };
        let saved = store.save(&scope, &prefs, 0).expect("save prefs");
        assert_eq!(saved.revision, 1);
        assert_eq!(saved.preferences.location, "/board");
        // Verify preference file is tiny (only preferences, never project payload).
        let pref_size = fs::metadata(store.path_for(&scope)).unwrap().len();
        assert!(pref_size < 1024, "preference file too large: {pref_size} bytes");
    }
    let task_mtime_after = fs::metadata(&task_path).unwrap().modified().unwrap();
    assert_eq!(task_mtime_before, task_mtime_after);

    // Reopen store (simulating restart) and verify scope isolation.
    let reopened = PreferenceStore::new(&prefs_dir);
    let loaded = reopened.load(&scope).expect("load scope");
    assert_eq!(loaded.preferences.theme, Theme::Dark);
    assert_eq!(loaded.preferences.density, Density::Compact);
    assert_eq!(loaded.preferences.location, "/board");
    for foreign in [foreign_account, foreign_origin, foreign_project] {
        let f = reopened.load(&foreign).expect("load foreign");
        assert_eq!(f.revision, 0);
        assert_eq!(f.preferences, ViewPreferences::default());
    }

    // Run the real `hodei-boards browser export` CLI command.
    let output = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .args(["browser", "export", "out-site"])
        .current_dir(&project_dir)
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_WORKSPACE_FILE")
        .output()
        .expect("run browser export");
    assert!(
        output.status.success(),
        "browser export failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let html = fs::read_to_string(export_dir.join("index.html")).expect("read index.html");
    let cli_snapshot = extract_embedded_snapshot(&html);

    // Compare exported artifact snapshot with `export_authorized_view` of the same profile.
    let ctx = ProjectContext::open(&project_dir).expect("open project");
    let artifact = export_authorized_view(&ctx, Sections::all(), &scope, &reopened)
        .expect("export authorized view");
    assert_eq!(artifact["manifestVersion"], EXPORT_MANIFEST_VERSION);
    assert_eq!(cli_snapshot["manifestVersion"], EXPORT_MANIFEST_VERSION);
    assert_eq!(artifact["snapshot"], cli_snapshot);
    assert_eq!(artifact["preferences"]["theme"], "dark");
    assert_eq!(artifact["preferences"]["density"], "compact");
    assert_eq!(artifact["preferences"]["location"], "/board");

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2_no_private_leak_compensation_revision_and_reversible_migration() {
    let root = scratch("ac2-privacy-history");
    let project_dir = root.join("project");
    let prefs_dir = root.join("prefs");
    make_project(&project_dir);

    let store = PreferenceStore::new(&prefs_dir);
    let scope = PreferenceScope::new("alice", "https://studio.local", "StudioTest").unwrap();
    let foreign = PreferenceScope::new("mallory", "https://studio.local", "StudioTest").unwrap();

    // Seed a foreign-scope preference that must never appear in alice's export.
    store
        .save(
            &foreign,
            &ViewPreferences {
                theme: Theme::Light,
                density: Density::Compact,
                location: "/admin-secret".to_string(),
            },
            0,
        )
        .expect("save foreign");

    // Open session for alice, confirm rev 1, then leave an unconfirmed local draft.
    let mut session = PreferenceSession::open(&store, scope.clone()).unwrap();
    session.apply_local(ViewPreferences {
        theme: Theme::Dark,
        density: Density::Comfortable,
        location: "/tasks?access_token=never-export".to_string(),
    });
    let r1 = session.confirm(&store).expect("confirm rev 1");
    assert_eq!(r1.revision, 1);

    session.apply_local(ViewPreferences {
        theme: Theme::Light,
        density: Density::Compact,
        location: "/unconfirmed-local-only".to_string(),
    });
    assert!(session.has_unconfirmed_changes());

    // Exported artifact must NOT contain drafts, tokens, foreign-scope data, or unconfirmed edits.
    let ctx = ProjectContext::open(&project_dir).expect("open project");
    let artifact = export_authorized_view(&ctx, Sections::all(), &scope, &store)
        .expect("export authorized view");
    let serialized = serde_json::to_string(&artifact).unwrap();
    assert!(!serialized.contains("never-export"));
    assert!(!serialized.contains("access_token"));
    assert!(!serialized.contains("Secret unconfirmed draft"));
    assert!(!serialized.contains("/admin-secret"));
    assert!(!serialized.contains("/unconfirmed-local-only"));
    assert_eq!(artifact["includesUnconfirmedChanges"], false);
    assert_eq!(artifact["preferences"]["location"], "/tasks");
    assert_eq!(artifact["preferences"]["revision"], 1);
    assert!(artifact.get("scope").and_then(|s| s.get("account")).is_none());

    // Local undo reverts only the unconfirmed local edit.
    session.undo_local().expect("undo local draft");
    assert!(!session.has_unconfirmed_changes());
    assert_eq!(session.confirmed_revision(), 1);
    // Undoing a confirmed change through local undo is rejected.
    assert!(session.undo_local().is_err());

    // Undoing after confirm requires a new revision and matching expected revision.
    assert!(session
        .compensate_after_confirm(&store, 1, 0, "stale attempt")
        .is_err());
    let r2 = session
        .compensate_after_confirm(&store, 1, 1, "rollback after review")
        .expect("compensate rev 1");
    assert_eq!(r2.revision, 2);
    assert_eq!(r2.preferences, ViewPreferences::default());
    assert_eq!(session.journal()[0].kind, ChangeKind::Confirmed);
    assert_eq!(session.journal()[1].kind, ChangeKind::Compensation);

    // Reversible migration v1 -> v2 -> v1.
    let legacy_scope = PreferenceScope::new("carol", "https://studio.local", "StudioTest").unwrap();
    let legacy_v1 = json!({
        "version": LEGACY_SCHEMA_VERSION,
        "account": "carol",
        "origin": "https://studio.local",
        "project": "StudioTest",
        "revision": 4,
        "theme": "dark",
        "density": "compact",
        "route": "/decisions?token=secret-v1",
        "token": "top-secret-token",
        "apiKey": "top-secret-api-key"
    });
    fs::write(
        store.path_for(&legacy_scope),
        serde_json::to_string_pretty(&legacy_v1).unwrap(),
    )
    .unwrap();

    let v2 = store.migrate_to_v2(&legacy_scope).expect("migrate v1->v2");
    assert_eq!(v2.schema_version, CURRENT_SCHEMA_VERSION);
    assert_eq!(v2.revision, 4);
    assert_eq!(v2.preferences.location, "/decisions");

    // Verify no file in the preferences directory retains raw legacy secrets or .v1.bak.
    for entry in fs::read_dir(&prefs_dir).expect("read prefs dir") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name().to_string_lossy().into_owned();
        assert!(!name.ends_with(".v1.bak"), "unexpected unsanitized backup file: {name}");
        let contents = fs::read_to_string(entry.path()).expect("read pref file");
        assert!(!contents.contains("top-secret-token"), "leaked token in {name}");
        assert!(!contents.contains("secret-v1"), "leaked query token in {name}");
        assert!(!contents.contains("top-secret-api-key"), "leaked apiKey value in {name}");
        assert!(!contents.contains("\"apiKey\""), "leaked apiKey key in {name}");
    }

    let back_to_v1 = store.rollback_to_v1(&legacy_scope).expect("rollback v2->v1");
    assert_eq!(back_to_v1["version"], LEGACY_SCHEMA_VERSION);
    assert_eq!(back_to_v1["route"], "/decisions");
    assert!(back_to_v1.get("token").is_none());
    assert!(back_to_v1.get("apiKey").is_none());

    let _ = fs::remove_dir_all(&root);
}
