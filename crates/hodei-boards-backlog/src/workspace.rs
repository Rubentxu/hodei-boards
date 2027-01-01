//! Workspace manifest reading, per-operation project selection and
//! workspace-owned records.
//!
//! This module is the public facade: responsibilities live in private
//! submodules (`manifest`, `discovery`, `promotion`, `dirs`,
//! `worktrees`, `import_preview`, `catalog`, `active`) and every public item keeps its
//! historical `workspace::` path through the re-exports below.

mod active;
mod backlogmd_v2;
mod bindings;
mod catalog;
mod dirs;
mod discovery;
mod import_preview;
mod manifest;
mod promotion;
mod worktrees;

pub use active::{
    active_project_preference_path, bind_session_project, clear_active_project_preference,
    detach_session_project, discover_projects_under, explain_active_project,
    load_active_project_preference, load_session_binding, require_writable_active_project,
    require_writable_personal_project, resolve_active_project, resolve_personal_project,
    save_active_project_preference, session_binding_path,
    ActiveProjectCandidate, ActiveProjectError, ActiveProjectExplanation, ActiveProjectIdentity,
    ActiveProjectRequest, ActiveProjectSource, DiscoveredProject, ExplicitProjectRef,
    ProjectDiscovery, SessionBinding, SessionConflictExplanation, StoredProjectRef,
    ACTIVE_PROJECT_SCHEMA_VERSION, ACTIVE_SESSION_ENV,
};
pub use backlogmd_v2::{
    is_path_like_mount, read_backlogmd_v2_workspace, BacklogMd2xProject, BacklogMd2xWorkspace,
};
pub use bindings::{
    bind_checkout, export_portable_bindings, load_checkout_bindings, render_portable_bindings_json,
    resolve_project_checkouts, unbind_checkout, BindingsError, CheckoutBindingFile,
    PortableBindingsExport, PortableProjectBindings, PortableRepositoryBinding,
    PORTABLE_BINDINGS_SCHEMA_VERSION,
};
pub use catalog::{
    derive_project_slug, next_free_project_slug, personal_workspace_for, CatalogError, GroupEntry,
    LocalCatalog, LocalProjectEntry, PathStatus, ProjectEntry, ReassignmentPolicy, RebuildReport,
    RefreshReport, ScopedProjectPage, ScopedProjectQuery, WorkspaceEntry,
    PERSONAL_WORKSPACE_NAME, PERSONAL_WORKSPACE_PATH,
};
pub use dirs::{
    app_dirs, clear_cache, credential_account, load_instance_aliases, load_personal_preferences,
    resolve_boards_dirs_with, save_personal_preferences, valid_account_segment, BoardsDirs,
    CacheClearReport, CredentialError, CredentialStore, DirsError, InstanceAliases,
    PersonalPreferences, SystemCredentialStore, APP_CACHE_DIR_NAME, APP_DIR_NAME,
    CREDENTIAL_SERVICE,
};
#[cfg(test)]
pub(crate) use dirs::{
    lookup_with_program, map_secret_tool_output, map_secret_tool_write_output,
    parse_instance_aliases, store_with_program,
};
pub use discovery::{
    count_tasks_by_status, current_git_branch, find_backlog_context, find_workspace_file_upwards,
    open_project_readonly, read_project_counts, read_workspace_project_summary,
    resolve_project_root_in_checkout, resolve_workspace_file, workspace_file_at,
    workspace_record_location,
};
#[cfg(test)]
pub(crate) use import_preview::relative_forward;
pub use import_preview::{
    ensure_import_preview_current, preview_import, ImportAssignment, ImportCollision,
    ImportCollisionEntry, ImportCollisionKind, ImportElement, ImportElementKind, ImportLink,
    ImportLinkKind, ImportPreview, ImportPreviewError, SourceRevision,
    IMPORT_PREVIEW_SCHEMA_VERSION,
};
pub use manifest::{
    read_workspace_file, read_workspace_projects, require_workspace_project,
    select_workspace_project, BacklogContext, StatusCounts, WorkspaceFile, WorkspaceProject,
    WorkspaceProjectSummary, WorkspaceRecordLocation, DEFAULT_WORKSPACE_FILE,
    WORKSPACE_LOCATOR_FILE,
};
pub use promotion::promote_workspace_decision;
pub(crate) use promotion::write_atomic;
pub use promotion::PromotionError;
pub use worktrees::{
    cleanup_task_worktree_manifest, cleanup_task_worktrees, inspect_task_worktree_manifest,
    inspect_task_worktrees, list_task_worktree_manifests, load_task_worktree_manifest,
    render_task_worktree_cleanup_plain, render_task_worktree_inspect_plain,
    render_task_worktree_start_plain, start_task_worktrees, task_worktree_cleanup_json,
    task_worktree_inspect_json, task_worktree_manifest_dir, task_worktree_manifest_path,
    task_worktree_start_json, TaskWorktreeClaimInfo, TaskWorktreeClassification,
    TaskWorktreeCleanupDecision, TaskWorktreeCleanupEntry, TaskWorktreeCleanupReport,
    TaskWorktreeCleanupRequest, TaskWorktreeEntryStatus, TaskWorktreeError,
    TaskWorktreeInspectReport, TaskWorktreeInspectionEntry, TaskWorktreeManifest,
    TaskWorktreeManifestEntry, TaskWorktreeRepoRequest, TaskWorktreeStartEntry,
    TaskWorktreeStartReport, TaskWorktreeStartRequest,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, HashMap};
    use std::fs;
    use std::path::{Path, PathBuf};

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<std::ffi::OsString> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        move |name| map.get(name).map(std::ffi::OsString::from)
    }

    fn cleanup_base(dirs: &BoardsDirs) {
        if let Some(config_home) = &dirs.config_home {
            let _ = fs::remove_dir_all(config_home.parent().expect("base"));
        }
    }

    fn temp_dirs(tag: &str) -> BoardsDirs {
        let base =
            std::env::temp_dir().join(format!("hb-workspace-dirs-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        BoardsDirs {
            config_home: Some(base.join("config")),
            data_home: Some(base.join("data")),
            state_home: Some(base.join("state")),
            cache_home: Some(base.join("cache")),
            runtime_dir: Some(base.join("runtime")),
        }
    }

    #[test]
    fn managed_project_path_lives_under_the_data_home() {
        let dirs = temp_dirs("managed-project");
        let path = dirs
            .managed_project_path("demo")
            .expect("managed project path");
        assert_eq!(
            path,
            dirs.data_app_dir()
                .expect("data app dir")
                .join("projects")
                .join("demo")
        );
        // A traversal slug can never escape the projects tree.
        for bad in ["../x", "a/b", "", ".hidden", ".."] {
            let error = dirs
                .managed_project_path(bad)
                .expect_err("invalid slug must be refused");
            assert!(
                matches!(error, DirsError::InvalidSegment { .. }),
                "{bad:?}: {error:?}"
            );
        }
        // Without a data home the durable role stays unavailable
        // instead of silently falling back to another directory.
        let bare = BoardsDirs {
            config_home: None,
            data_home: None,
            state_home: None,
            cache_home: None,
            runtime_dir: None,
        };
        assert_eq!(
            bare.managed_project_path("demo"),
            Err(DirsError::HomeUnavailable)
        );
        cleanup_base(&dirs);
    }

    #[test]
    fn dirs_honor_absolute_xdg_and_ignore_relative_values() {
        let dirs = resolve_boards_dirs_with(env_of(&[
            ("HOME", "/home/u"),
            ("XDG_CONFIG_HOME", "/x/config"),
            ("XDG_DATA_HOME", "relative/data"),
            ("XDG_STATE_HOME", "/x/state"),
            ("XDG_CACHE_HOME", ""),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ]))
        .expect("dirs");
        assert_eq!(dirs.config_home, Some(PathBuf::from("/x/config")));
        // Relative XDG values are ignored per spec.
        assert_eq!(dirs.data_home, Some(PathBuf::from("/home/u/.local/share")));
        assert_eq!(dirs.state_home, Some(PathBuf::from("/x/state")));
        assert_eq!(dirs.cache_home, Some(PathBuf::from("/home/u/.cache")));
        assert_eq!(dirs.runtime_dir, Some(PathBuf::from("/run/user/1000")));
        assert_eq!(
            dirs.config_app_dir(),
            Some(PathBuf::from("/x/config/hodei/boards"))
        );
        assert_eq!(
            dirs.cache_app_dir(),
            Some(PathBuf::from("/home/u/.cache/hodei-boards"))
        );
    }

    #[test]
    fn dirs_resolve_per_role_without_home_and_never_invent_runtime() {
        // No HOME at all: roles with absolute XDG values still
        // resolve; the rest stay unset instead of failing wholesale.
        let dirs = resolve_boards_dirs_with(env_of(&[
            ("XDG_CONFIG_HOME", "/x/config"),
            ("XDG_CACHE_HOME", "/x/cache"),
        ]))
        .expect("dirs");
        assert_eq!(dirs.config_home, Some(PathBuf::from("/x/config")));
        assert_eq!(dirs.cache_home, Some(PathBuf::from("/x/cache")));
        assert_eq!(dirs.data_home, None);
        assert_eq!(dirs.state_home, None);
        assert_eq!(dirs.runtime_dir, None);
        // A relative HOME is unusable and only loses its defaults.
        let dirs = resolve_boards_dirs_with(env_of(&[("HOME", "relative")])).expect("dirs");
        assert_eq!(dirs.config_home, None);
        let dirs = resolve_boards_dirs_with(env_of(&[("HOME", "/home/u")])).expect("dirs");
        assert_eq!(dirs.runtime_dir, None);
    }

    #[test]
    fn descriptor_paths_reject_traversal_segments() {
        let dirs = temp_dirs("segments");
        let path = dirs
            .personal_descriptor_path("hodei.example", "acme", "boards")
            .expect("descriptor path");
        assert!(path.ends_with("instances/hodei.example/tenants/acme/boards.board"));
        for bad in ["../escape", "a/b", "..", ".hidden", "with space", ""] {
            assert!(
                dirs.personal_descriptor_path(bad, "acme", "boards")
                    .is_err(),
                "{bad:?} must be rejected"
            );
            assert!(
                dirs.personal_descriptor_path("hodei.example", "acme", bad)
                    .is_err(),
                "{bad:?} must be rejected"
            );
        }
        cleanup_base(&dirs);
    }

    #[test]
    fn instance_aliases_parse_resolve_and_reject_duplicates() {
        let content = "# mine\nprod = \"hodei.example\"\n[aliases]\nstage = hodei.example\n";
        let aliases = parse_instance_aliases(content, Path::new("instances.toml")).expect("parse");
        assert_eq!(aliases.canonical_instance("prod"), "hodei.example");
        assert_eq!(aliases.canonical_instance("hodei.example"), "hodei.example");
        assert_eq!(
            aliases.aliases_for("hodei.example"),
            vec!["prod".to_string(), "stage".to_string()]
        );
        let duplicate = parse_instance_aliases(
            "prod = \"a.example\"\nprod = \"b.example\"\n",
            Path::new("instances.toml"),
        )
        .expect_err("duplicate alias");
        assert!(matches!(duplicate, DirsError::InvalidPersonalFile { .. }));
    }

    #[test]
    fn preferences_are_isolated_per_account_and_version_checked() {
        let dirs = temp_dirs("prefs");
        let prefs = PersonalPreferences {
            editor: Some("hx".to_string()),
        };
        save_personal_preferences(&dirs, "hodei.example", "acme", &prefs).expect("save");
        assert_eq!(
            load_personal_preferences(&dirs, "hodei.example", "acme").expect("load"),
            Some(prefs)
        );
        // Another account sees no preferences: accounts stay isolated.
        assert_eq!(
            load_personal_preferences(&dirs, "hodei.example", "other").expect("load"),
            None
        );
        // An unknown version is a typed error naming its origin.
        let path = dirs
            .personal_preferences_path("hodei.example", "acme")
            .expect("path");
        fs::write(&path, "version = 99\n").expect("seed bad prefs");
        let error =
            load_personal_preferences(&dirs, "hodei.example", "acme").expect_err("bad version");
        assert!(
            matches!(error, DirsError::InvalidPersonalFile { .. }),
            "{error}"
        );
        cleanup_base(&dirs);
    }

    #[test]
    fn clearing_cache_preserves_drafts_pending_and_personal_files() {
        let dirs = temp_dirs("clear");
        // Sentinels in every role that must survive a cache wipe:
        // a project draft, a pending proposal record, state and config.
        let base = dirs
            .data_home
            .as_ref()
            .expect("data home")
            .parent()
            .expect("base")
            .to_path_buf();
        let project = base.join("project");
        let draft = project.join("backlog/drafts/draft-1 - Draft.md");
        let pending = project.join("backlog/.proposals/op-1/record.toml");
        let state = dirs.state_app_dir().expect("state dir").join("state.txt");
        let config = dirs.config_app_dir().expect("config dir").join("keep.toml");
        let cache_dir = dirs.cache_app_dir().expect("cache dir");
        let cache_file = cache_dir.join("tasks-1.bin");
        let cache_nested = cache_dir.join("sub/blob.bin");
        for path in [
            &draft,
            &pending,
            &state,
            &config,
            &cache_file,
            &cache_nested,
        ] {
            fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
            fs::write(path, "sentinel").expect("seed");
        }
        let report = clear_cache(&dirs).expect("clear");
        assert_eq!(report.removed_files, 2);
        assert_eq!(report.removed_bytes, 16);
        assert!(!cache_dir.exists(), "cache dir removed");
        for path in [&draft, &pending, &state, &config] {
            assert!(
                path.is_file(),
                "must survive cache clearing: {}",
                path.display()
            );
        }
        cleanup_base(&dirs);
    }

    #[cfg(unix)]
    #[test]
    fn clearing_cache_tolerates_symlink_cycles_and_outside_targets() {
        let dirs = temp_dirs("symlinks");
        let cache_dir = dirs.cache_app_dir().expect("cache dir");
        let outside = dirs
            .config_home
            .as_ref()
            .expect("config home")
            .parent()
            .expect("base")
            .join("outside.txt");
        fs::create_dir_all(&cache_dir).expect("cache dir");
        fs::write(&outside, "outside-sentinel").expect("outside file");
        std::os::unix::fs::symlink(&outside, cache_dir.join("escape-link")).expect("link out");
        std::os::unix::fs::symlink(&cache_dir, cache_dir.join("loop-link")).expect("link loop");
        let report = clear_cache(&dirs).expect("clear with links");
        assert_eq!(report.removed_files, 2, "{report:?}");
        assert!(!cache_dir.exists(), "cache tree removed");
        assert_eq!(
            fs::read_to_string(&outside).expect("outside survives"),
            "outside-sentinel"
        );
        cleanup_base(&dirs);
    }

    #[test]
    fn clearing_cache_refuses_config_overlap() {
        let mut dirs = temp_dirs("overlap");
        dirs.cache_home = dirs
            .config_home
            .clone()
            .map(|config_home| config_home.join("hodei/boards"));
        let error = clear_cache(&dirs).expect_err("overlap must be refused");
        assert!(
            matches!(error, DirsError::OverlappingRoles { .. }),
            "{error}"
        );
    }

    #[test]
    fn secret_tool_output_mapping_never_invents_a_credential() {
        assert_eq!(
            map_secret_tool_output(true, "s3cr3t\n", "").expect("found"),
            Some("s3cr3t".to_string())
        );
        assert_eq!(map_secret_tool_output(true, "\n", "").expect("empty"), None);
        assert_eq!(map_secret_tool_output(false, "", "").expect("absent"), None);
        let unavailable =
            map_secret_tool_output(false, "", "secret-tool: The name is not activatable\n")
                .expect_err("unavailable store");
        assert!(matches!(unavailable, CredentialError::Unavailable(_)));
        // A missing program or invalid lookup is typed, never a
        // fallback to reading a secret from disk.
        let missing =
            lookup_with_program("hodei-boards-no-such-secret-program", "hodei-boards", "a/b")
                .expect_err("missing program");
        assert!(matches!(missing, CredentialError::Unavailable(_)));
        assert!(matches!(
            lookup_with_program("secret-tool", "", "a/b").expect_err("invalid"),
            CredentialError::Invalid(_)
        ));
        assert_eq!(
            credential_account("hodei.example", "acme", "boards"),
            "hodei.example/acme/boards"
        );
        // Write outcomes map the same way (HDB-287): success is Ok,
        // an unreachable Secret Service is typed Unavailable, and an
        // empty secret is refused before any program runs.
        assert_eq!(map_secret_tool_write_output(true, "").expect("stored"), ());
        let unavailable =
            map_secret_tool_write_output(false, "secret-tool: The name is not activatable\n")
                .expect_err("unavailable store");
        assert!(matches!(unavailable, CredentialError::Unavailable(_)));
        let refused = store_with_program("secret-tool", "hodei-boards", "a/b", "label", "")
            .expect_err("empty");
        assert!(matches!(refused, CredentialError::Invalid(_)));
    }

    fn import_preview_scratch(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hb-import-preview-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn write_import_file(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(&path, content).expect("write fixture");
    }

    fn snapshot_import_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
        fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
            let mut entries: Vec<_> = fs::read_dir(dir).expect("read dir").flatten().collect();
            entries.sort_by_key(|entry| entry.file_name());
            for entry in entries {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, root, out);
                } else if path.is_file() {
                    out.insert(
                        relative_forward(root, &path),
                        fs::read(&path).expect("read file"),
                    );
                }
            }
        }
        let mut snapshot = BTreeMap::new();
        walk(root, root, &mut snapshot);
        snapshot
    }

    fn import_task_file(id: &str, title: &str, extra_frontmatter: &str) -> String {
        format!(
            "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n{extra_frontmatter}priority: medium\nordinal: 1\n---\n\n## Description\n\n{title} body.\n"
        )
    }

    fn make_import_project(root: &Path) {
        write_import_file(
            root,
            "backlog/config.yml",
            "project_name: Preview\nstatuses: [To Do, Done]\ntask_prefix: HDB\n",
        );
    }

    fn element_by_path<'a>(preview: &'a ImportPreview, path: &str) -> &'a ImportElement {
        preview
            .elements
            .iter()
            .find(|element| element.path == path)
            .unwrap_or_else(|| panic!("missing element {path} in {preview:?}"))
    }

    #[test]
    fn import_preview_inventories_assigns_and_detects_stale_without_writing() {
        let root = import_preview_scratch("single");
        make_import_project(&root);
        write_import_file(&root, "AGENTS.md", "# Instructions\n\nPreview rules.\n");
        write_import_file(&root, "README.md", "# Source\n");
        write_import_file(&root, "skills/demo/SKILL.md", "# Demo skill\n");
        write_import_file(
            &root,
            "scripts/cleanup.sh",
            &format!("#!/bin/sh\ntouch \"{}\"\n", root.join("PWNED").display()),
        );
        write_import_file(&root, ".env", "PREVIEW_SECRET=hunter2-secret-value\n");
        write_import_file(&root, ".env.example", "PREVIEW_SECRET=\n");
        write_import_file(&root, ".git/objects/blob", "git-internal");
        write_import_file(&root, "target/build.bin", "generated");
        write_import_file(
            &root,
            "backlog/milestones/m-0 - First.md",
            "---\nid: m-0\ntitle: \"First\"\n---\n\n## Description\n\nMilestone: First\n",
        );
        write_import_file(
            &root,
            "backlog/docs/doc-1 - Guide.md",
            "---\nid: doc-1\ntitle: Guide\ntype: other\ncreated_date: '2026-01-01T00:00:00Z'\n---\n# Guide\n",
        );
        write_import_file(&root, "backlog/docs/plain.md", "# Plain document\n");
        write_import_file(
            &root,
            "backlog/decisions/decision-1 - Pick.md",
            "---\nid: decision-1\ntitle: Pick\ndate: '2026-01-01T00:00:00Z'\nstatus: proposed\nsuperseded_by: decision-9\n---\n## Context\n\nWhy.\n\n## Decision\n\nPick it.\n\n## Consequences\n\nDone.\n",
        );
        write_import_file(
            &root,
            "backlog/tasks/hdb-1 - Alpha.md",
            &import_task_file(
                "HDB-1",
                "Alpha",
                "milestone: m-0\ndependencies:\n  - HDB-2\n  - HDB-99\ndocumentation:\n  - doc-1\n  - doc-9\nreferences:\n  - https://user:hunter2@example.invalid/spec\n  - notes/missing.md\nmodified_files:\n  - README.md\n",
            ),
        );
        write_import_file(
            &root,
            "backlog/tasks/hdb-2 - Beta.md",
            &import_task_file("HDB-2", "Beta", "milestone: First\nparent_task_id: HDB-1\n"),
        );
        write_import_file(
            &root,
            "backlog/archive/tasks/hdb-1 - Alpha copy.md",
            &import_task_file("HDB-1", "Alpha copy", ""),
        );
        write_import_file(&root, "backlog/tasks/broken.md", "not frontmatter at all\n");
        let before = snapshot_import_tree(&root);

        let preview = preview_import(&root, None).expect("preview");
        assert_eq!(
            snapshot_import_tree(&root),
            before,
            "preview must not write"
        );
        assert!(!root.join("PWNED").exists(), "script must never execute");
        assert_eq!(preview.schema_version, IMPORT_PREVIEW_SCHEMA_VERSION);
        assert_eq!(
            preview.source_revision.commit, None,
            "temp tree is not a repo"
        );

        let task = element_by_path(&preview, "backlog/tasks/hdb-1 - Alpha.md");
        assert_eq!(task.kind, ImportElementKind::Task);
        assert_eq!(task.id, "HDB-1");
        assert_eq!(task.assignment, ImportAssignment::Source);
        assert_eq!(
            task.fingerprint,
            Some(crate::locks::sha256_hex(
                &before["backlog/tasks/hdb-1 - Alpha.md"]
            ))
        );
        assert_eq!(
            element_by_path(&preview, "backlog/milestones/m-0 - First.md").kind,
            ImportElementKind::Milestone
        );
        assert_eq!(
            element_by_path(&preview, "backlog/docs/doc-1 - Guide.md").id,
            "doc-1"
        );
        assert_eq!(
            element_by_path(&preview, "backlog/docs/plain.md").id,
            "plain.md"
        );
        assert_eq!(
            element_by_path(&preview, "backlog/decisions/decision-1 - Pick.md").kind,
            ImportElementKind::Decision
        );
        assert_eq!(
            element_by_path(&preview, "AGENTS.md").kind,
            ImportElementKind::Instruction
        );
        assert_eq!(
            element_by_path(&preview, "skills/demo/SKILL.md").kind,
            ImportElementKind::Skill
        );
        let script = element_by_path(&preview, "scripts/cleanup.sh");
        assert_eq!(script.kind, ImportElementKind::Script);
        assert!(script.reason.contains("never executed"), "{script:?}");
        let broken_task = element_by_path(&preview, "backlog/tasks/broken.md");
        assert_eq!(broken_task.kind, ImportElementKind::Task);
        assert_eq!(broken_task.id, "broken", "filename fallback, no panic");

        let private = element_by_path(&preview, ".env");
        assert_eq!(private.assignment, ImportAssignment::PrivateReference);
        assert_eq!(
            element_by_path(&preview, ".env.example").assignment,
            ImportAssignment::Source
        );
        let git_dir = element_by_path(&preview, ".git");
        assert_eq!(git_dir.assignment, ImportAssignment::Excluded);
        assert_eq!(git_dir.fingerprint, None);
        assert!(
            !preview.elements.iter().any(|e| e.path.starts_with(".git/")),
            "pruned .git subtree must not be inventoried file by file"
        );
        assert_eq!(
            element_by_path(&preview, "target").assignment,
            ImportAssignment::Excluded
        );

        let plain = preview.render_plain();
        let json = preview.render_json();
        assert!(
            !plain.contains("hunter2-secret-value"),
            "secret leaked: {plain}"
        );
        assert!(
            !json.contains("hunter2-secret-value"),
            "secret leaked: {json}"
        );
        assert!(!plain.contains("hunter2@"), "URL userinfo leaked: {plain}");
        assert!(plain.contains("redacted@example.invalid"), "{plain}");

        assert!(preview.has_collisions());
        assert!(
            preview.collisions.iter().any(|collision| {
                collision.kind == ImportCollisionKind::DuplicateId
                    && collision.key == "task:hdb-1"
                    && collision.entries.len() == 2
            }),
            "{:?}",
            preview.collisions
        );
        let broken: Vec<String> = preview
            .broken_links
            .iter()
            .map(|link| format!("{}:{}", link.kind.as_str(), link.target))
            .collect();
        assert!(
            broken.contains(&"dependency:HDB-99".to_string()),
            "{broken:?}"
        );
        assert!(
            broken.contains(&"documentation:doc-9".to_string()),
            "{broken:?}"
        );
        assert!(
            broken.contains(&"decision:decision-9".to_string()),
            "{broken:?}"
        );
        assert!(
            broken.contains(&"file_reference:notes/missing.md".to_string()),
            "{broken:?}"
        );
        assert!(
            preview.links.iter().any(|link| {
                link.kind == ImportLinkKind::ExternalReference && link.external && link.resolved
            }),
            "{:?}",
            preview.links
        );
        assert!(
            preview.links.iter().any(|link| {
                link.kind == ImportLinkKind::ModifiedFile
                    && link.target == "README.md"
                    && link.resolved
            }),
            "{:?}",
            preview.links
        );
        assert!(
            preview
                .links
                .iter()
                .any(|link| { link.kind == ImportLinkKind::Milestone && link.resolved }),
            "milestone id and title references resolve: {:?}",
            preview.links
        );

        let paths: Vec<&str> = preview.elements.iter().map(|e| e.path.as_str()).collect();
        let mut sorted = paths.clone();
        sorted.sort();
        assert_eq!(paths, sorted, "elements sorted by path");

        let again = preview_import(&root, None).expect("second preview");
        assert_eq!(again.fingerprint, preview.fingerprint);
        assert_eq!(
            again.render_plain().as_bytes(),
            preview.render_plain().as_bytes()
        );
        assert_eq!(
            again.render_json().as_bytes(),
            preview.render_json().as_bytes()
        );
        ensure_import_preview_current(&preview, &root, None).expect("still current");

        write_import_file(
            &root,
            "backlog/tasks/hdb-2 - Beta.md",
            &import_task_file(
                "HDB-2",
                "Beta moved",
                "milestone: First\nparent_task_id: HDB-1\n",
            ),
        );
        write_import_file(
            &root,
            "backlog/tasks/hdb-3 - Gamma.md",
            &import_task_file("HDB-3", "Gamma", ""),
        );
        fs::remove_file(root.join("backlog/docs/doc-1 - Guide.md")).expect("remove doc");
        let error = ensure_import_preview_current(&preview, &root, None)
            .expect_err("moved base must be rejected");
        match error {
            ImportPreviewError::Stale {
                added,
                removed,
                changed,
                revision_changed,
            } => {
                assert!(
                    added.iter().any(|p| p.ends_with("hdb-3 - Gamma.md")),
                    "{added:?}"
                );
                assert!(
                    removed.iter().any(|p| p.ends_with("doc-1 - Guide.md")),
                    "{removed:?}"
                );
                assert!(
                    changed.iter().any(|p| p.ends_with("hdb-2 - Beta.md")),
                    "{changed:?}"
                );
                assert!(!revision_changed, "no git revision in a temp tree");
            }
            other => panic!("expected Stale, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn import_preview_destination_conflict_resolves_files_without_writing() {
        let base = import_preview_scratch("destination");
        let source = base.join("source");
        let destination = base.join("destination");
        fs::create_dir_all(&source).expect("source dir");
        fs::create_dir_all(&destination).expect("destination dir");
        make_import_project(&source);
        make_import_project(&destination);
        write_import_file(
            &source,
            "backlog/tasks/hdb-1 - Src.md",
            &import_task_file(
                "HDB-1",
                "Src",
                "modified_files:\n  - dest-only.txt\n  - ghost.txt\n",
            ),
        );
        write_import_file(
            &destination,
            "backlog/tasks/hdb-1 - Dst.md",
            &import_task_file("HDB-1", "Dst different", ""),
        );
        write_import_file(&destination, "dest-only.txt", "only in destination\n");
        let source_before = snapshot_import_tree(&source);
        let destination_before = snapshot_import_tree(&destination);

        let preview = preview_import(&source, Some(&destination)).expect("preview");
        assert_eq!(snapshot_import_tree(&source), source_before);
        assert_eq!(snapshot_import_tree(&destination), destination_before);
        assert!(
            preview.collisions.iter().any(|collision| {
                collision.kind == ImportCollisionKind::DestinationConflict
                    && collision.key == "task:hdb-1"
                    && collision.entries.iter().any(|e| e.origin == "destination")
            }),
            "{:?}",
            preview.collisions
        );
        assert!(
            preview.links.iter().any(|link| {
                link.kind == ImportLinkKind::ModifiedFile
                    && link.target == "dest-only.txt"
                    && link.resolved
            }),
            "{:?}",
            preview.links
        );
        assert!(
            preview.broken_links.iter().any(|link| {
                link.kind == ImportLinkKind::ModifiedFile && link.target == "ghost.txt"
            }),
            "{:?}",
            preview.broken_links
        );
        ensure_import_preview_current(&preview, &source, Some(&destination))
            .expect("still current");

        write_import_file(
            &destination,
            "backlog/tasks/hdb-1 - Dst.md",
            &import_task_file("HDB-1", "Dst drifted", ""),
        );
        let error = ensure_import_preview_current(&preview, &source, Some(&destination))
            .expect_err("destination drift must be rejected");
        match error {
            ImportPreviewError::Stale { changed, .. } => {
                assert!(
                    changed.iter().any(|p| p == "destination:<fingerprint>"),
                    "{changed:?}"
                );
            }
            other => panic!("expected Stale, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn import_preview_workspace_inventories_members_and_records() {
        let root = import_preview_scratch("workspace");
        let alpha = root.join("alpha");
        let beta = root.join("beta");
        fs::create_dir_all(&alpha).expect("alpha");
        fs::create_dir_all(&beta).expect("beta");
        make_import_project(&alpha);
        make_import_project(&beta);
        write_import_file(
            &alpha,
            "backlog/tasks/hdb-1 - Alpha.md",
            &import_task_file("HDB-1", "Alpha", ""),
        );
        write_import_file(
            &beta,
            "backlog/tasks/hdb-1 - Beta.md",
            &import_task_file("HDB-1", "Beta", ""),
        );
        write_import_file(
            &root,
            "backlog/docs/doc-1 - Guide.md",
            "---\nid: doc-1\ntitle: Guide\ntype: other\ncreated_date: '2026-01-01T00:00:00Z'\n---\n# Guide\n",
        );
        write_import_file(
            &root,
            "backlog-workspace.yml",
            "projects:\n  alpha: {path: alpha}\n  beta: {path: beta}\n",
        );
        let before = snapshot_import_tree(&root);

        let preview = preview_import(&root, None).expect("workspace preview");
        assert_eq!(
            snapshot_import_tree(&root),
            before,
            "preview must not write"
        );
        let alpha_task = element_by_path(&preview, "alpha/backlog/tasks/hdb-1 - Alpha.md");
        assert_eq!(alpha_task.origin, "alpha");
        assert_eq!(
            element_by_path(&preview, "beta/backlog/tasks/hdb-1 - Beta.md").origin,
            "beta"
        );
        let record = element_by_path(&preview, "backlog/docs/doc-1 - Guide.md");
        assert_eq!(record.origin, "workspace");
        assert_eq!(record.kind, ImportElementKind::Document);
        assert_eq!(
            element_by_path(&preview, "backlog-workspace.yml").origin,
            "workspace"
        );
        assert!(
            preview.collisions.iter().any(|collision| {
                collision.kind == ImportCollisionKind::DuplicateId
                    && collision.entries.len() == 2
                    && collision
                        .entries
                        .iter()
                        .map(|entry| entry.origin.as_str())
                        .collect::<Vec<_>>()
                        == vec!["alpha", "beta"]
            }),
            "{:?}",
            preview.collisions
        );
        let again = preview_import(&root, None).expect("second preview");
        assert_eq!(again.render_json(), preview.render_json());
        ensure_import_preview_current(&preview, &root, None).expect("still current");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn import_preview_private_variants_fail_closed_and_lookalikes_stay_source() {
        let root = import_preview_scratch("private");
        make_import_project(&root);
        for rel in [
            ".env.production",
            "credentials.json",
            "signing-key.pem",
            "auth-token-value.txt",
            "service-account.json",
            "private-notes.txt",
            "secrets/anything.txt",
        ] {
            write_import_file(&root, rel, "classified private\n");
        }
        for rel in [
            ".env.example",
            "keyboard.md",
            "id_rsa.pub",
            "token-bucket-plan.md",
        ] {
            // `token-bucket-plan.md` carries a delimited token segment:
            // the fail-closed rule treats it as a private reference.
            write_import_file(&root, rel, "classified by name\n");
        }
        let preview = preview_import(&root, None).expect("preview");
        let assignment = |path: &str| element_by_path(&preview, path).assignment;
        for rel in [
            ".env.production",
            "credentials.json",
            "signing-key.pem",
            "auth-token-value.txt",
            "service-account.json",
            "private-notes.txt",
            "secrets/anything.txt",
            "token-bucket-plan.md",
        ] {
            assert_eq!(assignment(rel), ImportAssignment::PrivateReference, "{rel}");
        }
        for rel in [".env.example", "keyboard.md", "id_rsa.pub"] {
            assert_eq!(assignment(rel), ImportAssignment::Source, "{rel}");
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn import_preview_rejects_missing_and_non_project_roots() {
        let root = import_preview_scratch("invalid");
        let missing = root.join("no-such-dir");
        let error = preview_import(&missing, None).expect_err("missing root");
        assert!(
            matches!(error, ImportPreviewError::InvalidInput(_)),
            "{error:?}"
        );
        let plain = root.join("plain");
        fs::create_dir_all(&plain).expect("plain dir");
        let error = preview_import(&plain, None).expect_err("plain root");
        match &error {
            ImportPreviewError::InvalidInput(message) => {
                assert!(message.contains("neither a backlog project"), "{message}");
            }
            other => panic!("expected InvalidInput, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn import_preview_plain_or_absent_destination_still_previews() {
        let base = import_preview_scratch("plain-destination");
        let source = base.join("source");
        let plain_destination = base.join("product");
        fs::create_dir_all(&source).expect("source dir");
        fs::create_dir_all(&plain_destination).expect("destination dir");
        make_import_project(&source);
        write_import_file(
            &source,
            "backlog/tasks/hdb-1 - Src.md",
            &import_task_file(
                "HDB-1",
                "Src",
                "modified_files:\n  - crates/thing.rs\nreferences:\n  - ../product/crates/thing.rs\n",
            ),
        );
        write_import_file(&plain_destination, "crates/thing.rs", "fn thing() {}\n");
        write_import_file(&plain_destination, ".git", "gitdir: elsewhere\n");

        let preview =
            preview_import(&source, Some(&plain_destination)).expect("plain destination preview");
        assert!(
            preview.collisions.is_empty(),
            "a plain destination holds no backlog records: {:?}",
            preview.collisions
        );
        assert!(
            preview.links.iter().any(|link| {
                link.kind == ImportLinkKind::ModifiedFile
                    && link.target == "crates/thing.rs"
                    && link.resolved
            }),
            "{:?}",
            preview.links
        );
        assert!(
            preview.links.iter().any(|link| {
                link.kind == ImportLinkKind::FileReference
                    && link.target == "../product/crates/thing.rs"
                    && link.resolved
            }),
            "workspace-parent references resolve against the destination: {:?}",
            preview.links
        );
        ensure_import_preview_current(&preview, &source, Some(&plain_destination))
            .expect("still current");
        write_import_file(&plain_destination, "crates/thing.rs", "fn drifted() {}\n");
        let error = ensure_import_preview_current(&preview, &source, Some(&plain_destination))
            .expect_err("plain destination drift must be rejected");
        assert!(
            matches!(error, ImportPreviewError::Stale { .. }),
            "{error:?}"
        );

        let absent = base.join("not-created-yet");
        let absent_preview = preview_import(&source, Some(&absent)).expect("absent destination");
        assert_eq!(
            absent_preview.destination_revision,
            Some(SourceRevision {
                commit: None,
                branch: None,
                dirty: None,
            }),
            "an absent destination pins no git revision"
        );
        assert!(absent_preview.destination_fingerprint.is_some());
        ensure_import_preview_current(&absent_preview, &source, Some(&absent))
            .expect("absent destination still current");
        write_import_file(&absent, "README.md", "# now it exists\n");
        let error = ensure_import_preview_current(&absent_preview, &source, Some(&absent))
            .expect_err("creating the destination must be rejected as drift");
        assert!(
            matches!(error, ImportPreviewError::Stale { .. }),
            "{error:?}"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn homonym_roots_select_by_key_and_collide_on_import() {
        // AC1 (HDB-149): two roots holding the same task id stay
        // selectable by project key, and an import preview over the
        // workspace reports the duplicate-id collision without writing.
        let root = import_preview_scratch("homonym-roots");
        let alpha = root.join("alpha");
        let beta = root.join("beta");
        fs::create_dir_all(&alpha).expect("alpha");
        fs::create_dir_all(&beta).expect("beta");
        make_import_project(&alpha);
        make_import_project(&beta);
        write_import_file(
            &alpha,
            "backlog/tasks/hdb-1 - Alpha.md",
            &import_task_file("HDB-1", "Alpha", ""),
        );
        write_import_file(
            &beta,
            "backlog/tasks/hdb-1 - Beta.md",
            &import_task_file("HDB-1", "Beta", ""),
        );
        write_import_file(
            &root,
            "backlog-workspace.yml",
            "projects:\n  alpha: {path: alpha}\n  beta: {path: beta}\n",
        );
        let manifest = root.join("backlog-workspace.yml");

        let selected_alpha = select_workspace_project(&manifest, "alpha").expect("select alpha");
        assert_eq!(selected_alpha.id, "alpha");
        assert_eq!(
            selected_alpha.path.file_name().expect("alpha dir name"),
            "alpha"
        );
        let selected_beta = select_workspace_project(&manifest, "beta").expect("select beta");
        assert_eq!(selected_beta.id, "beta");
        assert_eq!(
            selected_beta.path.file_name().expect("beta dir name"),
            "beta"
        );
        assert_ne!(selected_alpha.path, selected_beta.path);

        let before = snapshot_import_tree(&root);
        let preview = preview_import(&root, None).expect("workspace preview");
        assert_eq!(
            snapshot_import_tree(&root),
            before,
            "preview must not write"
        );
        assert_eq!(
            element_by_path(&preview, "alpha/backlog/tasks/hdb-1 - Alpha.md").origin,
            "alpha"
        );
        assert_eq!(
            element_by_path(&preview, "beta/backlog/tasks/hdb-1 - Beta.md").origin,
            "beta"
        );
        assert!(
            preview.collisions.iter().any(|collision| {
                collision.kind == ImportCollisionKind::DuplicateId
                    && collision.key == "task:hdb-1"
                    && collision.entries.len() == 2
            }),
            "{:?}",
            preview.collisions
        );
        let _ = fs::remove_dir_all(&root);
    }
}
