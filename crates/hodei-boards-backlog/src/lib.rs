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
pub mod config;
pub mod decisions;
mod decisions_sections;
/// Corpus diagnosis and repair.
pub mod doctor;
pub mod documents;
pub mod extension;
/// Fuse-compatible fuzzy search core.
pub mod fuse;
pub mod git_port;
pub mod git_write;
pub mod lifecycle;
pub mod locks;
/// Milestone filter resolution for task lists.
pub mod milestone_filter;
/// Milestone files and planning operations.
pub mod milestones;
pub mod mutate;
pub mod project;
pub mod promotion;
pub mod questions;
pub mod render;
/// Shared task, document and decision search.
pub mod search;
pub mod status_callback;
pub mod structured;
pub mod task;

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
pub use extension::{
    build_export_document, existing_extension_fields, extension_import_blocker, parse_extension,
    prepare_import, prepare_import_for_task, render_extension_block, BaselinePayload,
    ExistingExtensionFields, ExportDocument, ExtensionPayload, ExtensionStatus, IdentityResolution,
    ImportOutcome, NamespaceInfo, ParsedExtension, RawField, RawSection, EXPORT_SCHEMA,
};
pub use git_port::{GitPort, LocalGitPort, NoGitPort};
pub use git_write::{CommitFailure, GitWriteError};
pub use lifecycle::{
    archive_draft, archive_task, delete_task, demote_task, edit_draft, find_task, healthy_drafts,
    list_drafts, names_task_exactly, promote_draft, resolve_draft_path, restore_task, view_draft,
    LifecycleError, VacatedOutcome,
};
pub use project::{
    find_project_root, has_git_repository, initialize_project, normalize_project_backlog_directory,
    resolve_backlog_directory, resolve_runtime_cwd, BacklogDirectoryResolution, ConfigLocation,
    InitOptions, InitOutcome, ProjectContext, ProjectError,
};
pub use render::{
    render_draft_list_json, render_task_list_json, render_task_list_plain, render_task_view_json,
    render_task_view_plain, sort_for_list,
};
pub use status_callback::{
    execute_status_callback, CallbackProfile, StatusCallbackOptions, StatusCallbackResult,
};
pub use task::{
    initial_status, is_initial_status, is_terminal_status, load_all_tasks, load_archived_tasks,
    load_tasks, parse_task, resolve_task, resolve_task_for_view, section_tasks, sort_tasks,
    task_ids_equal, task_readiness, terminal_status, ChecklistItem, Task, TaskError, TaskReadiness,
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
