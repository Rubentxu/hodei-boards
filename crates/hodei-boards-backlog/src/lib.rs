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

pub mod config;
pub mod project;
pub mod render;
pub mod task;

pub use config::{
    decision_status_values, parse_config, priority_options, project_values, serialize_config,
    task_type_values, BacklogConfig, ConfigDocument, ConfigError, DEFAULT_DECISION_STATUSES,
    DEFAULT_PRIORITIES, DEFAULT_STATUSES, DEFAULT_TASK_TYPES,
};
pub use project::{
    find_project_root, has_git_repository, initialize_project, normalize_project_backlog_directory,
    resolve_backlog_directory, resolve_runtime_cwd, BacklogDirectoryResolution, ConfigLocation,
    InitOptions, InitOutcome, ProjectContext, ProjectError,
};
pub use render::{
    render_task_list_json, render_task_list_plain, render_task_view_json, render_task_view_plain,
    sort_for_list,
};
pub use task::{
    initial_status, is_initial_status, is_terminal_status, load_all_tasks, load_archived_tasks,
    load_tasks, parse_task, resolve_task, section_tasks, sort_tasks, task_ids_equal,
    task_readiness, terminal_status, ChecklistItem, Task, TaskError, TaskReadiness,
};

/// Managed Backlog.md agent guidelines written to AGENTS.md by init.
pub const AGENTS_GUIDELINES: &str = include_str!("../assets/AGENTS.md");

/// Writes the managed AGENTS.md guideline file into a project root.
///
/// Returns the typed project error when the file cannot be written.
pub fn write_agents_guidelines(root: &std::path::Path) -> Result<(), ProjectError> {
    let path = root.join("AGENTS.md");
    std::fs::write(&path, AGENTS_GUIDELINES).map_err(|error| ProjectError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    })
}
