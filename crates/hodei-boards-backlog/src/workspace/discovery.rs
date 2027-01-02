//! Workspace context discovery and read-only project summaries:
//! locates the manifest (or single project) for a directory, resolves
//! the workspace records store, and reads per-project status counts
//! without opening any project for writing.

use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::config::DEFAULT_STATUSES;
use crate::project::{
    normalize_project_backlog_directory, resolve_backlog_directory, BacklogDirectoryResolution,
};

use super::manifest::{
    directory_identity, node_io_message, read_workspace_file, resolve_lexical, BacklogContext,
    StatusCounts, WorkspaceProject, WorkspaceProjectSummary, WorkspaceRecordLocation,
    DEFAULT_WORKSPACE_FILE, WORKSPACE_LOCATOR_FILE,
};

pub(super) fn absolute_lexical(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut result = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}

/// Finds the workspace manifest selected by a folder, if any.
///
/// A `.backlog-workspace` locator beside the manifest names a
/// non-default manifest file; both selectors present at once is an error.
pub fn workspace_file_at(directory: &Path) -> Result<Option<PathBuf>, String> {
    let standard = directory.join(DEFAULT_WORKSPACE_FILE);
    let locator = directory.join(WORKSPACE_LOCATOR_FILE);
    if !locator.exists() {
        return Ok(if standard.exists() {
            Some(standard)
        } else {
            None
        });
    }
    let content =
        fs::read_to_string(&locator).map_err(|error| node_io_message("open", &locator, &error))?;
    let name = content
        .strip_suffix("\r\n")
        .or_else(|| content.strip_suffix('\n'))
        .unwrap_or(&content)
        .to_string();
    let plain_name = !name.is_empty()
        && name != "."
        && name != ".."
        && Path::new(&name)
            .file_name()
            .is_some_and(|file| file == name.as_str())
        && !name.contains('/');
    if !plain_name {
        return Err(format!(
            "Invalid {}: expected a workspace filename in this folder.",
            locator.display()
        ));
    }
    if name != DEFAULT_WORKSPACE_FILE && standard.exists() {
        return Err(format!(
            "Both {} and {} select a workspace. Keep one default or use --workspace-file <path>.",
            standard.display(),
            locator.display()
        ));
    }
    Ok(Some(directory.join(name)))
}

fn backlog_context_at(directory: &Path) -> Result<Option<BacklogContext>, String> {
    let resolution = resolve_backlog_directory(directory);
    if resolution.config_path.is_some() || directory.join("backlog.json").is_file() {
        return Ok(Some(BacklogContext::Project(directory.to_path_buf())));
    }
    Ok(workspace_file_at(directory)?.map(BacklogContext::Workspace))
}

/// Resolves a project root beneath `checkout_root`, rejecting any
/// lexical or symbolic-link escape outside that root.
///
/// The subdirectory is already validated as relative by
/// [`hodei_boards_core::RepositorySubdirectory`]; this function adds the
/// filesystem boundary: every existing component is inspected with
/// `symlink_metadata`, and a symbolic link is only accepted when its
/// canonical target resolves successfully inside the canonical checkout
/// root. A dangling or unresolvable link is refused instead of being
/// treated as an ordinary missing path, and every canonical prefix must
/// stay under the root. Reading never creates the root or the project
/// directory.
pub fn resolve_project_root_in_checkout(
    checkout_root: &Path,
    subdirectory: Option<&hodei_boards_core::RepositorySubdirectory>,
) -> Result<PathBuf, String> {
    if !checkout_root.is_absolute() {
        return Err(format!(
            "Checkout root {} must be an absolute path.",
            checkout_root.display()
        ));
    }
    if checkout_root
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(format!(
            "Checkout root {} escapes its root.",
            checkout_root.display()
        ));
    }
    let mut candidate = checkout_root.to_path_buf();
    if let Some(subdirectory) = subdirectory {
        for segment in subdirectory.as_str().split('/') {
            if segment.is_empty() || segment == "." || segment == ".." {
                return Err(format!(
                    "Subdirectory {subdirectory} escapes the checkout root."
                ));
            }
            candidate.push(segment);
        }
    }
    if !candidate.starts_with(checkout_root)
        || candidate
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(format!(
            "Path {} escapes checkout root {}.",
            candidate.display(),
            checkout_root.display()
        ));
    }
    let root_canonical = canonicalize_symlinks_strict(checkout_root)?;
    let mut current = root_canonical.clone();
    if let Some(subdirectory) = subdirectory {
        for segment in subdirectory.as_str().split('/') {
            if segment.is_empty() || segment == "." || segment == ".." {
                return Err(format!(
                    "Subdirectory {subdirectory} escapes the checkout root."
                ));
            }
            let next = current.join(segment);
            match fs::symlink_metadata(&next) {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    let target = fs::canonicalize(&next).map_err(|_| {
                        format!(
                            "Path {} has a symbolic link whose target cannot be verified inside checkout root {}.",
                            candidate.display(),
                            checkout_root.display()
                        )
                    })?;
                    if !target.starts_with(&root_canonical) {
                        return Err(format!(
                            "Path {} escapes checkout root {} through a symbolic link.",
                            candidate.display(),
                            checkout_root.display()
                        ));
                    }
                    current = target;
                }
                Ok(_) => {
                    current = next;
                    if !current.starts_with(&root_canonical) {
                        return Err(format!(
                            "Path {} escapes checkout root {} through a symbolic link.",
                            candidate.display(),
                            checkout_root.display()
                        ));
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    current = next;
                }
                Err(error) => return Err(node_io_message("lstat", &next, &error)),
            }
        }
    }
    Ok(candidate)
}

/// Canonicalizes a path component by component, refusing any symbolic
/// link whose target cannot be resolved instead of treating its missing
/// target as an ordinary nonexistent tail.
fn canonicalize_symlinks_strict(path: &Path) -> Result<PathBuf, String> {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => resolved.push(prefix.as_os_str()),
            Component::RootDir => resolved.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                return Err(format!("Path {} escapes its root.", path.display()));
            }
            Component::Normal(segment) => {
                let next = resolved.join(segment);
                match fs::symlink_metadata(&next) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        let target = fs::canonicalize(&next).map_err(|_| {
                            format!(
                                "Symbolic link {} cannot be resolved to verify its target.",
                                next.display()
                            )
                        })?;
                        resolved = target;
                    }
                    Ok(_) => resolved = next,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => resolved = next,
                    Err(error) => return Err(node_io_message("lstat", &next, &error)),
                }
            }
        }
    }
    Ok(resolved)
}

/// Finds the enclosing project or workspace starting at a directory.
///
/// A project owns its descendants even when an ancestor folder holds a
/// workspace listing it. An explicit workspace file short-circuits the
/// walk, and Git's work-tree root is consulted last.
pub fn find_backlog_context(
    start_dir: &Path,
    workspace_file: Option<&str>,
) -> Result<Option<BacklogContext>, String> {
    if let Some(file) = workspace_file {
        return Ok(Some(BacklogContext::Workspace(resolve_lexical(
            start_dir, file,
        ))));
    }
    let mut current = start_dir.to_path_buf();
    loop {
        if let Some(context) = backlog_context_at(&current)? {
            return Ok(Some(context));
        }
        let parent = current.parent().map(Path::to_path_buf);
        match parent {
            Some(parent) if parent != current => current = parent,
            _ => break,
        }
    }
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(start_dir)
        .output();
    if let Ok(output) = output {
        if output.status.success() {
            let root = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !root.is_empty() {
                return backlog_context_at(Path::new(&root));
            }
        }
    }
    Ok(None)
}

/// Resolves the manifest to read: an explicit file, the enclosing
/// workspace, or the default name in the working directory.
pub fn resolve_workspace_file(cwd: &Path, explicit: Option<&str>) -> Result<PathBuf, String> {
    if let Some(file) = explicit {
        return Ok(resolve_lexical(cwd, file));
    }
    match find_backlog_context(cwd, None)? {
        Some(BacklogContext::Workspace(file)) => Ok(file),
        _ => Ok(cwd.join(DEFAULT_WORKSPACE_FILE)),
    }
}

/// Finds the nearest enclosing workspace manifest, walking past
/// project roots as well as plain folders.
///
/// [`find_backlog_context`] stops at the nearest project because a
/// project owns its descendants; explicit `--workspace-project`
/// selection is different: naming a key already says a workspace is
/// meant, so entering from a subdirectory of a member project must
/// still find the manifest above that project (HDB-67).
pub fn find_workspace_file_upwards(start_dir: &Path) -> Result<Option<PathBuf>, String> {
    let mut current = start_dir.to_path_buf();
    loop {
        if let Some(file) = workspace_file_at(&current)? {
            return Ok(Some(file));
        }
        let Some(parent) = current.parent().map(Path::to_path_buf) else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent;
    }
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(start_dir)
        .output();
    if let Ok(output) = output {
        if output.status.success() {
            let root = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !root.is_empty() {
                if let Some(file) = workspace_file_at(Path::new(&root))? {
                    return Ok(Some(file));
                }
            }
        }
    }
    Ok(None)
}

/// Whether a root configuration would bind a project to a built-in
/// backlog folder that does not exist yet.
fn has_automatic_project_directory(project_root: &Path) -> bool {
    let root_config = project_root.join("backlog.config.yml");
    let Ok(content) = fs::read_to_string(&root_config) else {
        return false;
    };
    let mut has_project_name = false;
    let mut has_backlog_directory = false;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        let Some(colon) = line.find(':') else {
            continue;
        };
        let key = line[..colon].trim();
        let value = line[colon + 1..]
            .trim()
            .trim_matches(|ch| ch == '"' || ch == '\'');
        if (key == "project_name" || key == "projectName") && !value.is_empty() {
            has_project_name = true;
        }
        if (key == "backlog_directory" || key == "backlogDirectory")
            && normalize_project_backlog_directory(value).is_some()
        {
            has_backlog_directory = true;
        }
    }
    has_project_name && !has_backlog_directory
}

/// Resolves a folder through existing ancestors so a not-yet-created
/// records folder still compares by its eventual canonical location.
fn canonical_folder(path: &Path) -> Result<PathBuf, String> {
    match fs::canonicalize(path) {
        Ok(canonical) => Ok(canonical),
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                return Err(node_io_message("lstat", path, &error));
            }
            let parent = path.parent().unwrap_or(path);
            if parent == path {
                return Err(node_io_message("lstat", path, &error));
            }
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            Ok(canonical_folder(parent)?.join(name))
        }
    }
}

const RECORD_FOLDERS: [&str; 5] = ["", "docs", "decisions", "archive/docs", "archive/decisions"];

fn record_locations(data: &Path) -> Result<Vec<(PathBuf, String)>, String> {
    let mut locations = Vec::new();
    for folder in RECORD_FOLDERS {
        let canonical = canonical_folder(&data.join(folder))?;
        let identity = directory_identity(&canonical)?;
        locations.push((canonical, identity));
    }
    Ok(locations)
}

/// Reads a manifest and proves its records store is separate from every
/// member project's storage, so workspace records can never be exposed
/// or written through another scope.
pub fn workspace_record_location(file: &Path) -> Result<WorkspaceRecordLocation, String> {
    let parsed = read_workspace_file(file)?;
    let root = absolute_lexical(file)
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let workspace = record_locations(&root.join(&parsed.records_directory))?;
    let mut roots: Vec<PathBuf> = vec![root.clone()];
    roots.extend(parsed.projects.iter().map(|project| project.path.clone()));
    for project_root in &roots {
        let resolution = resolve_backlog_directory(project_root);
        let data_folders: Vec<PathBuf> = if has_automatic_project_directory(project_root) {
            vec![project_root.join("backlog"), project_root.join(".backlog")]
        } else if resolution.config_path.is_some() {
            resolution.backlog_path.clone().into_iter().collect()
        } else {
            Vec::new()
        };
        for data_folder in data_folders {
            for (data_path, data_identity) in record_locations(&data_folder)? {
                let overlaps = workspace.iter().any(|(store_path, store_identity)| {
                    *store_identity == data_identity
                        || data_path.starts_with(store_path)
                        || store_path.starts_with(&data_path)
                });
                if overlaps {
                    return Err(format!(
                        "Workspace records overlap project storage at {}. Set backlog_directory in {} to a separate folder.",
                        data_path.display(),
                        file.display()
                    ));
                }
            }
        }
    }
    Ok(WorkspaceRecordLocation {
        root,
        records_directory: parsed.records_directory,
        projects: parsed.projects,
    })
}

/// Counts tasks under their configured column spellings, in configured
/// order; an unconfigured status keeps its own spelling at the end.
pub fn count_tasks_by_status(task_statuses: &[String], configured: &[String]) -> StatusCounts {
    let mut counts: StatusCounts = configured
        .iter()
        .map(|status| (status.clone(), 0))
        .collect();
    for status in task_statuses {
        let key = status.trim().to_lowercase();
        let resolved = configured
            .iter()
            .find(|candidate| candidate.trim().to_lowercase() == key)
            .cloned()
            .unwrap_or_else(|| status.clone());
        if let Some((_, count)) = counts.iter_mut().find(|(name, _)| *name == resolved) {
            *count += 1;
        } else {
            counts.push((resolved, 1));
        }
    }
    counts
}

fn configured_task_prefix(config: &crate::config::BacklogConfig, config_path: &Path) -> String {
    if let Some(prefix) = config
        .task_prefix
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        return prefix.to_string();
    }
    // Older configurations spell the same value as a nested prefixes map.
    if let Ok(content) = fs::read_to_string(config_path) {
        let mut in_prefixes = false;
        for raw_line in content.lines() {
            let trimmed = raw_line.trim_start();
            let indent = raw_line.len() - trimmed.len();
            if indent == 0 {
                in_prefixes = trimmed.starts_with("prefixes:");
                continue;
            }
            if in_prefixes {
                if let Some(value) = trimmed.strip_prefix("task:") {
                    let value = value.trim().trim_matches(|ch| ch == '"' || ch == '\'');
                    if !value.is_empty() {
                        return value.to_string();
                    }
                }
            }
        }
    }
    "task".to_string()
}

/// Opens a checkout for reading without migrating or writing anything.
pub fn open_project_readonly(
    project_path: &Path,
) -> Result<crate::project::ProjectContext, String> {
    let resolution: BacklogDirectoryResolution = resolve_backlog_directory(project_path);
    let config_path = resolution
        .config_path
        .clone()
        .ok_or_else(|| "No readable Backlog project configuration found.".to_string())?;
    let content = fs::read_to_string(&config_path)
        .map_err(|error| node_io_message("open", &config_path, &error))?;
    let mut config = crate::config::parse_config(&content, &config_path)
        .map_err(|error| error.to_string())?
        .config;
    if config.task_prefix.is_none() {
        config.task_prefix = Some(configured_task_prefix(&config, &config_path));
    }
    if config.statuses.is_empty() {
        config.statuses = DEFAULT_STATUSES
            .iter()
            .map(|value| (*value).to_string())
            .collect();
    }
    let backlog_dir_name = resolution
        .backlog_dir_name
        .clone()
        .unwrap_or_else(|| "backlog".to_string());
    let backlog_path = resolution
        .backlog_path
        .clone()
        .unwrap_or_else(|| project_path.join(&backlog_dir_name));
    let checkout = if config.filesystem_only == Some(true) {
        None
    } else {
        crate::project::checkout_identity_at(project_path)
    };
    Ok(crate::project::ProjectContext {
        root: project_path.to_path_buf(),
        backlog_dir_name,
        backlog_path,
        config_path,
        config_source: resolution
            .config_source
            .unwrap_or(crate::project::ConfigLocation::Folder),
        config,
        config_written: false,
        checkout,
    })
}

fn summary_error(project: &WorkspaceProject, message: String) -> WorkspaceProjectSummary {
    WorkspaceProjectSummary {
        id: project.id.clone(),
        name: project.name.clone().unwrap_or_else(|| project.id.clone()),
        path: project.path.clone(),
        task_prefix: None,
        status_counts: None,
        error: Some(message),
    }
}

/// Summarizes one manifest entry for a listing: display name, task
/// prefix and active task counts, or the reason it cannot be read.
pub fn read_workspace_project_summary(project: &WorkspaceProject) -> WorkspaceProjectSummary {
    if let Some(error) = &project.error {
        return summary_error(project, error.clone());
    }
    let context = match open_project_readonly(&project.path) {
        Ok(context) => context,
        Err(message) => return summary_error(project, message),
    };
    let tasks = match crate::task::load_tasks(&context) {
        Ok(tasks) => tasks,
        Err(error) => return summary_error(project, error.to_string()),
    };
    let statuses: Vec<String> = tasks.iter().map(|task| task.status.clone()).collect();
    let name = project
        .name
        .clone()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            if context.config.project_name.trim().is_empty() {
                project.id.clone()
            } else {
                context.config.project_name.clone()
            }
        });
    WorkspaceProjectSummary {
        id: project.id.clone(),
        name,
        path: project.path.clone(),
        task_prefix: context.config.task_prefix.clone(),
        status_counts: Some(count_tasks_by_status(&statuses, &context.config.statuses)),
        error: None,
    }
}

/// Reads one checkout's counts for an overview: the project name, counts
/// by status and the number of non-terminal active tasks.
pub fn read_project_counts(
    project_path: &Path,
) -> Result<(crate::project::ProjectContext, StatusCounts, u64), String> {
    let context = open_project_readonly(project_path)?;
    let tasks = crate::task::load_tasks(&context).map_err(|error| error.to_string())?;
    let statuses: Vec<String> = tasks.iter().map(|task| task.status.clone()).collect();
    let counts = count_tasks_by_status(&statuses, &context.config.statuses);
    let terminal = context
        .config
        .statuses
        .last()
        .filter(|value| !value.trim().is_empty());
    let terminal_count = match terminal {
        Some(terminal) => counts
            .iter()
            .find(|(name, _)| name == terminal)
            .map(|(_, count)| *count)
            .unwrap_or(0),
        None => 0,
    };
    let open = (tasks.len() as u64).saturating_sub(terminal_count);
    Ok((context, counts, open))
}

/// Current Git branch of a checkout, when Git can name one.
pub fn current_git_branch(project_path: &Path) -> Option<String> {
    let output = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(project_path)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!branch.is_empty() && branch != "HEAD").then_some(branch)
}
