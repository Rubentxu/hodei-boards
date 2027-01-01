//! Backlog.md-compatible format adaptation for Hodei Boards.
//!
//! This crate translates between the Git-native Markdown/Backlog.md format
//! and the pure domain types of hodei-boards-core: project configuration
//! preservation, root discovery, project layout initialization, task reading
//! with legacy/CRLF tolerance, and plain/JSON rendering.
//!
//! It performs no Git commits, no network access and no authorization
//! decisions. Reading and initialization are filesystem-only.

#![forbid(unsafe_code)]

pub mod board_order;
pub mod branch_view;
pub mod browser_host;
/// Native claim reservations and eligibility explanation.
pub mod claims;
pub mod config;
pub mod decisions;
mod decisions_sections;
/// Corpus diagnosis and repair.
pub mod doctor;
pub mod documents;
pub mod evidence;
pub mod extension;
/// Fuse-compatible fuzzy search core.
pub mod fuse;
/// Optional local commit-message conventions and Task-Id trailer (HDB-83).
pub mod git_commit_msg;
/// Git branch, commit and merge registry reconciled from hook events (HDB-80).
pub mod git_events;
/// Local Git hook lifecycle: delegating install, status, doctor and uninstall (HDB-79).
pub mod git_hooks;
pub mod git_port;
pub mod git_write;
pub mod lifecycle;
pub mod locks;
/// Borrowed Markdown line spans outside fenced code blocks (HDB-137).
pub(crate) mod markdown_lines;
/// Milestone filter resolution for task lists.
pub mod milestone_filter;
/// Milestone files and planning operations.
pub mod milestones;
pub mod mutate;
pub mod planning;
pub mod project;
pub mod promotion;
/// Change proposal sidecar store (HDB-34 / AG-04).
pub mod proposals;
pub mod questions;
pub mod render;
/// Repository discovery, attachment and selective cloning (HDB-71).
pub mod repo_registry;
/// Shared task, document and decision search.
pub mod search;
pub mod status_callback;
pub mod structured;
pub mod task;
pub mod workspace;

pub use config::{
    decision_status_values, parse_config, priority_options, project_values, serialize_config,
    task_type_values, BacklogConfig, ConfigDocument, ConfigError, ConfigNumber,
    DEFAULT_DECISION_STATUSES, DEFAULT_PRIORITIES, DEFAULT_STATUSES, DEFAULT_TASK_TYPES,
};
pub use documents::{
    document_id_key, document_ids_equal, document_selector,
    get_document_sub_path_from_relative_path, is_document_file_selector, normalize_document_id,
    normalize_document_relative_path, normalize_document_sub_path, Document, DocumentChange,
    DocumentCreateInput, DocumentError, DocumentKind, DocumentSelectorKind, DocumentStore,
    DocumentUpdateInput, ARCHIVED_DOCUMENT_NOTICE, DOCUMENT_TYPE_VALUES,
};
pub use evidence::{
    artifact_state, build_export, criterion_at, current_criteria, execute_command,
    execute_command_with_profile, mint_record_id, render_report_plain, report_for,
    report_for_with_freshness, report_with, report_with_freshness,
    report_with_freshness_and_rewrites, EvidenceStoreError, FileEvidenceStore,
};
pub use extension::{
    build_export_document, existing_extension_fields, extension_import_blocker, parse_extension,
    prepare_import, prepare_import_for_task, read_planning_fields, render_extension_block,
    BaselinePayload, ExistingExtensionFields, ExportDocument, ExtensionPayload, ExtensionStatus,
    IdentityResolution, ImportOutcome, NamespaceInfo, ParsedExtension, PlanningPatch,
    PlanningPatchError, PlanningRead, RawField, RawSection, EXPORT_SCHEMA,
};
pub use git_commit_msg::{
    apply_commit_conventions, commit_convention_warning, ensure_task_trailer,
    is_safe_public_task_id, resolve_commit_trailer_mode, resolve_task_candidates,
    run_commit_msg_hook, task_id_from_path, trailer_task_ids, validate_commit_message,
    CommitMsgHookAction, CommitMsgHookOutcome, CommitTrailerMode, TaskTrailerCandidates,
    COMMIT_TRAILER_MODE_CONFIG, COMMIT_TRAILER_MODE_ENV, TASK_TRAILER_KEY,
};
pub use git_events::{
    git_push_registry_path, git_registry_path, load_git_push_registry, load_git_registry,
    reconcile_git_events, record_boards_commit, record_provider_push_event,
    rewrite_pairs_from_links, verify_git_pushes, GitEventsError, GitLink, GitLinkKind,
    GitLinkSource, GitPushVerifyReport, GitReconcileReport, ProviderPushEvent,
    GIT_PUSH_QUERY_TIMEOUT_SECS, GIT_PUSH_REGISTRY_FILE, GIT_REGISTRY_FILE,
};
pub use git_hooks::{
    diagnose_hooks, inspect_hooks, install_hooks, managed_hook_script, record_hook_event,
    record_hook_event_occurrence, record_hook_event_with_checkout, uninstall_hooks, EventId,
    GitHooksError, HookCheckoutCapture, HookDoctorReport, HookEventReceipt, HookFinding,
    HookInstallOutcome, HookManagerDetection, HookManagerKind, HookState, HookStatus,
    HookUninstallOutcome, HooksOptions, HooksStatus, IdempotencyKey, HOOKS_MANIFEST_FILE,
    HOOK_EVENTS_FILE, HOOK_FAILURES_FILE, HOOK_RECEIPTS_DIR, MANAGED_HOOKS,
};
pub use git_port::{GitPort, LocalGitPort, NoGitPort};
pub use git_write::{CommitFailure, GitWriteError};
pub use lifecycle::{
    archive_draft, archive_task, delete_task, demote_task, edit_draft, find_task, healthy_drafts,
    list_drafts, names_task_exactly, promote_draft, resolve_draft_path, restore_task, view_draft,
    LifecycleError, VacatedOutcome,
};
pub use planning::{assign_planning, PlanningAssignError, PlanningAssignment};
pub use project::{
    canonical_repository_url, checkout_identity_at, declared_repository_matches,
    explain_project_resolution, explain_project_resolution_with_dirs, find_project_candidates,
    find_project_root, git_remotes_at, git_toplevel_at, has_git_repository, initialize_project,
    normalize_project_backlog_directory, parse_board_association, resolve_backlog_directory,
    resolve_project_root_for_open, resolve_runtime_cwd, AssociationOrigin,
    BacklogDirectoryResolution, BoardAssociation, CheckoutIdentity, ConfigLocation, GitRemote,
    InitOptions, InitOutcome, ProjectCandidateExplanation, ProjectContext, ProjectError,
    ProjectResolutionExplanation, RepositoryExplanation, BOARD_ASSOCIATION_FILE,
    EXPLAIN_SCHEMA_VERSION, PERSONAL_ASSOCIATION_ENV,
};
pub use proposals::{
    FileProposalStore, ProposalStoreError, StoredConflict, StoredDraft, StoredOperation,
    StoredPreview, StoredPreviewItem, StoredResolution, PROPOSALS_SCHEMA_VERSION,
};
pub use render::{
    render_draft_list_json, render_task_list_json, render_task_list_plain, render_task_view_json,
    render_task_view_plain, sort_for_list,
};
pub use repo_registry::{
    attach_repository, clone_repository, detach_repository, discover_preview,
    discover_repositories, load_repositories, CloneOutcome, RepoRegistryError, RepositoriesFile,
    RepositoryRecord, DEFAULT_DISCOVER_DEPTH,
};
pub use status_callback::{
    execute_status_callback, CallbackProfile, StatusCallbackOptions, StatusCallbackResult,
};
pub use task::{
    apply_completion_transition, history_stamp, initial_status, is_initial_status,
    is_terminal_status, load_all_tasks, load_all_tasks_light, load_archived_tasks,
    load_archived_tasks_card_light, load_tasks, load_tasks_card_light, parse_task, parse_task_file,
    resolve_task, resolve_task_for_view, section_tasks, sort_tasks, task_cache_location,
    task_ids_equal, task_readiness, terminal_status, validate_task_cache_file, ChecklistItem,
    LifecycleDateOrigin, LifecycleStamp, Task, TaskCacheLocation, TaskCardLoadStats, TaskError,
    TaskOrigin, TaskReadiness,
};
pub use workspace::{
    active_project_preference_path, app_dirs, bind_session_project, cleanup_task_worktree_manifest,
    cleanup_task_worktrees, clear_active_project_preference, clear_cache, count_tasks_by_status,
    credential_account, current_git_branch, derive_project_slug, detach_session_project,
    discover_projects_under,
    ensure_import_preview_current, explain_active_project, find_backlog_context,
    find_workspace_file_upwards, inspect_task_worktree_manifest, inspect_task_worktrees,
    is_path_like_mount, list_task_worktree_manifests, load_active_project_preference,
    load_instance_aliases, load_personal_preferences, load_session_binding,
    load_task_worktree_manifest, next_free_project_slug, open_project_readonly,
    personal_workspace_for, preview_import, promote_workspace_decision,
    read_backlogmd_v2_workspace, read_project_counts, read_workspace_file,
    read_workspace_project_summary, read_workspace_projects,
    bind_checkout, export_portable_bindings, load_checkout_bindings,
    render_portable_bindings_json, resolve_project_checkouts, resolve_project_root_in_checkout,
    unbind_checkout,
    render_task_worktree_cleanup_plain, render_task_worktree_inspect_plain,
    render_task_worktree_start_plain, require_workspace_project, require_writable_active_project,
    resolve_active_project, resolve_boards_dirs_with, resolve_workspace_file,
    save_active_project_preference, save_personal_preferences, select_workspace_project,
    session_binding_path, start_task_worktrees, task_worktree_cleanup_json,
    task_worktree_inspect_json, task_worktree_manifest_dir, task_worktree_manifest_path,
    task_worktree_start_json, valid_account_segment, workspace_file_at, workspace_record_location,
    BindingsError, CheckoutBindingFile, PortableBindingsExport, PortableProjectBindings,
    PortableRepositoryBinding, PORTABLE_BINDINGS_SCHEMA_VERSION,
    ActiveProjectCandidate, ActiveProjectError, ActiveProjectExplanation, ActiveProjectIdentity,
    ActiveProjectRequest, ActiveProjectSource, BacklogContext, BacklogMd2xProject,
    BacklogMd2xWorkspace, BoardsDirs, CacheClearReport, CatalogError, CredentialError,
    CredentialStore, DirsError, DiscoveredProject, ExplicitProjectRef, GroupEntry,
    ImportAssignment, ImportCollision, ImportCollisionEntry, ImportCollisionKind, ImportElement,
    ImportElementKind, ImportLink, ImportLinkKind, ImportPreview, ImportPreviewError,
    InstanceAliases, LocalCatalog, LocalProjectEntry, PathStatus, PersonalPreferences,
    ProjectDiscovery, ProjectEntry, PromotionError, ReassignmentPolicy, RebuildReport,
    RefreshReport, SessionBinding, SessionConflictExplanation, SourceRevision, StatusCounts,
    StoredProjectRef, SystemCredentialStore, TaskWorktreeClaimInfo, TaskWorktreeClassification,
    TaskWorktreeCleanupDecision, TaskWorktreeCleanupEntry, TaskWorktreeCleanupReport,
    TaskWorktreeCleanupRequest, TaskWorktreeEntryStatus, TaskWorktreeError,
    TaskWorktreeInspectReport, TaskWorktreeInspectionEntry, TaskWorktreeManifest,
    TaskWorktreeManifestEntry, TaskWorktreeRepoRequest, TaskWorktreeStartEntry,
    TaskWorktreeStartReport, TaskWorktreeStartRequest, WorkspaceEntry, WorkspaceFile,
    WorkspaceProject, WorkspaceProjectSummary, WorkspaceRecordLocation,
    ACTIVE_PROJECT_SCHEMA_VERSION, ACTIVE_SESSION_ENV, APP_CACHE_DIR_NAME, APP_DIR_NAME,
    CREDENTIAL_SERVICE, DEFAULT_WORKSPACE_FILE, IMPORT_PREVIEW_SCHEMA_VERSION,
    PERSONAL_WORKSPACE_NAME, PERSONAL_WORKSPACE_PATH,
};

/// Managed Backlog.md agent guidelines written by init.
pub const AGENTS_GUIDELINES: &str = include_str!("../assets/AGENTS.md");

/// Start marker of the managed guideline block embedded in agent files.
pub const AGENT_GUIDELINES_BEGIN: &str = "<!-- BACKLOG.MD GUIDELINES START -->";

/// End marker of the managed guideline block embedded in agent files.
pub const AGENT_GUIDELINES_END: &str = "<!-- BACKLOG.MD GUIDELINES END -->";

fn updated_agent_guidelines(existing: Option<&str>) -> String {
    let Some(existing) = existing else {
        return AGENTS_GUIDELINES.to_string();
    };
    let Some(start) = existing.find(AGENT_GUIDELINES_BEGIN) else {
        let mut next = existing.to_string();
        if !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(AGENTS_GUIDELINES);
        return next;
    };
    let Some(relative_end) = existing[start..].find(AGENT_GUIDELINES_END) else {
        return existing.to_string();
    };
    let end = start + relative_end + AGENT_GUIDELINES_END.len();
    let block = AGENTS_GUIDELINES
        .strip_prefix('\n')
        .unwrap_or(AGENTS_GUIDELINES);
    let mut next = String::new();
    next.push_str(&existing[..start]);
    next.push_str(block);
    next.push_str(&existing[end..]);
    next
}

/// Writes or updates one managed agent guideline file inside a project root.
///
/// Existing content around the managed markers is preserved. Returns the typed
/// project error when the file cannot be written.
pub fn write_agent_instruction_file(
    root: &std::path::Path,
    relative_path: &str,
) -> Result<(), ProjectError> {
    let path = root.join(relative_path);
    let existing = std::fs::read_to_string(&path).ok();
    let next = updated_agent_guidelines(existing.as_deref());
    if existing.as_deref() == Some(next.as_str()) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| ProjectError::Io {
            path: parent.display().to_string(),
            message: error.to_string(),
        })?;
    }
    std::fs::write(&path, next).map_err(|error| ProjectError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    })
}

/// Writes the managed AGENTS.md guideline file into a project root.
///
/// Returns the typed project error when the file cannot be written.
pub fn write_agents_guidelines(root: &std::path::Path) -> Result<(), ProjectError> {
    write_agent_instruction_file(root, "AGENTS.md")
}

/// Start marker of the legacy MCP guideline block embedded in agent files.
const MCP_AGENT_GUIDELINES_BEGIN: &str = "<!-- BACKLOG.MD MCP GUIDELINES START -->";

/// End marker of the legacy MCP guideline block embedded in agent files.
const MCP_AGENT_GUIDELINES_END: &str = "<!-- BACKLOG.MD MCP GUIDELINES END -->";

/// Outcome of refreshing one agent instruction file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentInstructionOutcome {
    /// The file did not exist and was created with the managed block.
    Created,
    /// The file existed and its content changed.
    Updated,
    /// The file already held the current content and was left untouched.
    Unchanged,
}

/// Removes every complete guideline section delimited by the given markers.
///
/// The removal also absorbs the whitespace the block sits on: trailing spaces
/// or tabs before the start marker, one preceding newline (with its carriage
/// return), and one following CRLF or LF. Returns the remaining content,
/// whether anything was removed, and the offset where the first removed
/// section started.
fn strip_guideline_section(content: &str, begin: &str, end: &str) -> (String, bool, Option<usize>) {
    let mut result = content.to_string();
    let mut removed = false;
    let mut first_index: Option<usize> = None;
    loop {
        let Some(start) = result.find(begin) else {
            break;
        };
        let Some(relative_end) = result[start..].find(end) else {
            break;
        };
        let end_index = start + relative_end + end.len();
        let bytes = result.as_bytes();
        let mut removal_start = start;
        while removal_start > 0 && matches!(bytes[removal_start - 1], b' ' | b'\t') {
            removal_start -= 1;
        }
        if removal_start > 0 && bytes[removal_start - 1] == b'\n' {
            removal_start -= 1;
            if removal_start > 0 && bytes[removal_start - 1] == b'\r' {
                removal_start -= 1;
            }
        } else if removal_start > 0 && bytes[removal_start - 1] == b'\r' {
            removal_start -= 1;
        }
        let mut removal_end = end_index;
        if removal_end < bytes.len() && bytes[removal_end] == b'\r' {
            removal_end += 1;
        }
        if removal_end < bytes.len() && bytes[removal_end] == b'\n' {
            removal_end += 1;
        }
        if first_index.is_none() {
            first_index = Some(removal_start);
        }
        let mut next = String::with_capacity(result.len());
        next.push_str(&result[..removal_start]);
        next.push_str(&result[removal_end..]);
        result = next;
        removed = true;
    }
    (result, removed, first_index)
}

fn write_agent_instruction_content(
    path: &std::path::Path,
    content: &str,
) -> Result<(), ProjectError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| ProjectError::Io {
            path: parent.display().to_string(),
            message: error.to_string(),
        })?;
    }
    std::fs::write(path, content).map_err(|error| ProjectError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    })
}

/// Refreshes the managed CLI guideline block in one agent instruction file.
///
/// This mirrors the oracle update: a legacy MCP block is dropped, an existing
/// CLI block is replaced in place by the current wrapped block, other content
/// is preserved, and a file whose block cannot be parsed (start marker without
/// end marker) is left unchanged. A missing or unreadable file receives the
/// wrapped block on its own. Returns the typed project error when the file
/// cannot be written.
pub fn update_agent_instruction_file(
    root: &std::path::Path,
    relative_path: &str,
) -> Result<AgentInstructionOutcome, ProjectError> {
    let path = root.join(relative_path);
    let exists = path.exists();
    let Some(existing) = std::fs::read_to_string(&path).ok() else {
        write_agent_instruction_content(&path, AGENTS_GUIDELINES)?;
        return Ok(if exists {
            AgentInstructionOutcome::Updated
        } else {
            AgentInstructionOutcome::Created
        });
    };
    let (after_mcp, _, _) = strip_guideline_section(
        &existing,
        MCP_AGENT_GUIDELINES_BEGIN,
        MCP_AGENT_GUIDELINES_END,
    );
    let (after_default, removed, first_index) =
        strip_guideline_section(&after_mcp, AGENT_GUIDELINES_BEGIN, AGENT_GUIDELINES_END);
    let final_content = if removed {
        let at = first_index.unwrap_or(after_default.len());
        let mut next = String::with_capacity(after_default.len() + AGENTS_GUIDELINES.len());
        next.push_str(&after_default[..at]);
        next.push_str(AGENTS_GUIDELINES);
        next.push_str(&after_default[at..]);
        next
    } else if after_default.contains(AGENT_GUIDELINES_BEGIN) {
        return Ok(AgentInstructionOutcome::Unchanged);
    } else {
        let mut next = after_default;
        if !next.ends_with('\n') {
            next.push('\n');
        }
        next.push_str(AGENTS_GUIDELINES);
        next
    };
    if final_content == existing {
        return Ok(AgentInstructionOutcome::Unchanged);
    }
    write_agent_instruction_content(&path, &final_content)?;
    Ok(AgentInstructionOutcome::Updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hodei-boards-agent-test-{}-{tag}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    #[test]
    fn update_creates_missing_file_with_wrapped_block() {
        let root = scratch_dir("create");
        let outcome = update_agent_instruction_file(&root, "AGENTS.md").expect("update");
        assert_eq!(outcome, AgentInstructionOutcome::Created);
        let written = std::fs::read_to_string(root.join("AGENTS.md")).expect("read");
        assert_eq!(written, AGENTS_GUIDELINES);
        let again = update_agent_instruction_file(&root, "AGENTS.md").expect("update again");
        assert_eq!(again, AgentInstructionOutcome::Unchanged);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn update_replaces_stale_block_and_drops_mcp_block() {
        let root = scratch_dir("replace");
        let stale = "Top\n<!-- BACKLOG.MD MCP GUIDELINES START -->\nMCP OLD\n<!-- BACKLOG.MD MCP GUIDELINES END -->\n<!-- BACKLOG.MD GUIDELINES START -->\n<!-- backlog.md-instructions-version: 0.0.1 -->\nOLD\n<!-- BACKLOG.MD GUIDELINES END -->\nBottom\n";
        std::fs::write(root.join("AGENTS.md"), stale).expect("seed");
        let outcome = update_agent_instruction_file(&root, "AGENTS.md").expect("update");
        assert_eq!(outcome, AgentInstructionOutcome::Updated);
        let written = std::fs::read_to_string(root.join("AGENTS.md")).expect("read");
        let expected = format!("Top{AGENTS_GUIDELINES}Bottom\n");
        assert_eq!(written, expected);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn update_appends_block_and_leaves_unclosed_block_untouched() {
        let root = scratch_dir("append");
        std::fs::write(root.join("CLAUDE.md"), "Mine\n").expect("seed");
        let outcome = update_agent_instruction_file(&root, "CLAUDE.md").expect("update");
        assert_eq!(outcome, AgentInstructionOutcome::Updated);
        let written = std::fs::read_to_string(root.join("CLAUDE.md")).expect("read");
        assert_eq!(written, format!("Mine\n{AGENTS_GUIDELINES}"));
        std::fs::write(
            root.join("GEMINI.md"),
            "Keep\n<!-- BACKLOG.MD GUIDELINES START -->\nunclosed\n",
        )
        .expect("seed");
        let outcome = update_agent_instruction_file(&root, "GEMINI.md").expect("update");
        assert_eq!(outcome, AgentInstructionOutcome::Unchanged);
        let kept = std::fs::read_to_string(root.join("GEMINI.md")).expect("read");
        assert!(kept.starts_with("Keep\n"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
