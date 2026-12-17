//! Project root discovery, configuration loading and local project layout.

use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::config::{parse_config, serialize_config, BacklogConfig, ConfigError, ConfigNumber};

/// Where the project configuration file lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigLocation {
    /// config.yml inside the backlog folder.
    Folder,
    /// backlog.config.yml at the project root.
    Root,
}

/// Errors provoked by runtime directory, project or initialization input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectError {
    /// An explicit working directory override does not exist or is not a directory.
    InvalidRuntimeCwd {
        /// Override source label (--cwd or BACKLOG_CWD).
        source: String,
        /// Resolved path that failed validation.
        path: String,
    },
    /// No Backlog.md project was found from the working directory.
    NotFound,
    /// Configuration parsing failed with a value error.
    Config(ConfigError),
    /// The requested backlog directory is absolute, outside the project or empty.
    InvalidBacklogDirectory,
    /// A custom backlog directory requires root configuration discovery.
    CustomBacklogDirectoryRequiresRootConfig,
    /// Git initialization was requested in a directory without a Git repository.
    GitRepositoryRequired,
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system error message.
        message: String,
    },
}

impl fmt::Display for ProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRuntimeCwd { source, path } => {
                write!(f, "Invalid directory from {source}: {path}")
            }
            Self::NotFound => write!(f, "No Backlog.md project found. Run \x60backlog init\x60 to initialize."),
            Self::Config(error) => error.fmt(f),
            Self::InvalidBacklogDirectory => write!(
                f,
                "Invalid --backlog-dir value. Use 'backlog', '.backlog', or a project-relative path inside the project."
            ),
            Self::CustomBacklogDirectoryRequiresRootConfig => {
                write!(f, "Custom backlog directories require root config discovery.")
            }
            Self::GitRepositoryRequired => write!(
                f,
                "No Git repository found and no interactive terminal is available. Run \x60git init\x60 first, pass --no-git, or rerun in an interactive terminal to choose."
            ),
            Self::Io { path, message } => write!(f, "Cannot access {path}: {message}"),
        }
    }
}

impl std::error::Error for ProjectError {}

impl From<ConfigError> for ProjectError {
    fn from(error: ConfigError) -> Self {
        Self::Config(error)
    }
}

fn io_error(path: &Path, error: std::io::Error) -> ProjectError {
    ProjectError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// Normalizes a project-relative backlog directory, rejecting absolute or
/// escaping paths. Mirrors the oracle's lexical normalization.
#[must_use]
pub fn normalize_project_backlog_directory(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let is_absolute = trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'/' || bytes[2] == b'\\'));
    if is_absolute {
        return None;
    }
    let replaced = trimmed.replace('\\', "/");
    let mut segments: Vec<&str> = Vec::new();
    for segment in replaced.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if segments.is_empty() {
                    return None;
                }
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        return None;
    }
    Some(segments.join("/"))
}

#[derive(Debug, Clone)]
struct RootConfigMetadata {
    project_name: Option<String>,
    backlog_directory: Option<String>,
}

fn file_exists(path: &Path) -> bool {
    path.is_file()
}

fn directory_exists(path: &Path) -> bool {
    path.is_dir()
}

fn parse_root_config_metadata(content: &str) -> RootConfigMetadata {
    let mut metadata = RootConfigMetadata {
        project_name: None,
        backlog_directory: None,
    };
    for raw_line in content.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line).trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(colon) = line.find(':') else {
            continue;
        };
        let key = line[..colon].trim();
        let value = line[colon + 1..]
            .trim()
            .trim_matches(|c| c == '\'' || c == '"')
            .to_string();
        if (key == "project_name" || key == "projectName") && !value.is_empty() {
            metadata.project_name = Some(value);
            continue;
        }
        if key == "backlog_directory" || key == "backlogDirectory" {
            metadata.backlog_directory = normalize_project_backlog_directory(&value);
        }
    }
    metadata
}

fn read_root_config_metadata(path: &Path) -> Option<RootConfigMetadata> {
    if !file_exists(path) {
        return None;
    }
    let content = fs::read_to_string(path).ok()?;
    let metadata = parse_root_config_metadata(&content);
    if metadata.project_name.is_some() {
        Some(metadata)
    } else {
        None
    }
}

fn resolve_folder_config_path(backlog_path: &Path) -> Option<PathBuf> {
    let primary = backlog_path.join("config.yml");
    if file_exists(&primary) {
        return Some(primary);
    }
    let alternate = backlog_path.join("config.yaml");
    if file_exists(&alternate) {
        return Some(alternate);
    }
    None
}

struct BuiltInDirectory {
    name: String,
    path: PathBuf,
}

fn resolve_built_in_backlog_directory(project_root: &Path) -> Option<BuiltInDirectory> {
    let default_path = project_root.join("backlog");
    let hidden_path = project_root.join(".backlog");
    let default_exists = directory_exists(&default_path);
    let hidden_exists = directory_exists(&hidden_path);
    let default_config = if default_exists {
        resolve_folder_config_path(&default_path)
    } else {
        None
    };
    let hidden_config = if hidden_exists {
        resolve_folder_config_path(&hidden_path)
    } else {
        None
    };
    if default_config.is_some() {
        return Some(BuiltInDirectory {
            name: "backlog".to_string(),
            path: default_path,
        });
    }
    if hidden_config.is_some() {
        return Some(BuiltInDirectory {
            name: ".backlog".to_string(),
            path: hidden_path,
        });
    }
    if default_exists {
        return Some(BuiltInDirectory {
            name: "backlog".to_string(),
            path: default_path,
        });
    }
    if hidden_exists {
        return Some(BuiltInDirectory {
            name: ".backlog".to_string(),
            path: hidden_path,
        });
    }
    None
}

/// Resolved location of the backlog directory and configuration file.
#[derive(Debug, Clone)]
pub struct BacklogDirectoryResolution {
    /// Project root directory.
    pub project_root: PathBuf,
    /// Project-relative backlog directory name when known.
    pub backlog_dir_name: Option<String>,
    /// Absolute backlog directory path when known.
    pub backlog_path: Option<PathBuf>,
    /// Configuration file path when the directory is a project.
    pub config_path: Option<PathBuf>,
    /// Configuration source (folder config or root config).
    pub config_source: Option<ConfigLocation>,
    /// Root configuration path that was consulted.
    pub root_config_path: PathBuf,
    /// Whether a root configuration file exists.
    pub root_config_exists: bool,
}

/// Resolves the backlog directory and configuration file for a project root.
///
/// Mirrors upstream precedence: a root config with project metadata selects
/// its declared folder; otherwise built-in backlog/ wins over .backlog/.
#[must_use]
pub fn resolve_backlog_directory(project_root: &Path) -> BacklogDirectoryResolution {
    let root_config_path = project_root.join("backlog.config.yml");
    let root_config_exists = file_exists(&root_config_path);
    if root_config_exists {
        if let Some(metadata) = read_root_config_metadata(&root_config_path) {
            return resolve_from_root_config(
                project_root,
                &root_config_path,
                metadata.backlog_directory.as_deref(),
            );
        }
    }
    let Some(built_in) = resolve_built_in_backlog_directory(project_root) else {
        return BacklogDirectoryResolution {
            project_root: project_root.to_path_buf(),
            backlog_dir_name: None,
            backlog_path: None,
            config_path: None,
            config_source: None,
            root_config_path,
            root_config_exists,
        };
    };
    let folder_config = resolve_folder_config_path(&built_in.path);
    BacklogDirectoryResolution {
        project_root: project_root.to_path_buf(),
        backlog_dir_name: Some(built_in.name),
        backlog_path: Some(built_in.path),
        config_path: folder_config.clone(),
        config_source: folder_config.as_ref().map(|_| ConfigLocation::Folder),
        root_config_path,
        root_config_exists,
    }
}

fn resolve_from_root_config(
    project_root: &Path,
    root_config_path: &Path,
    backlog_directory: Option<&str>,
) -> BacklogDirectoryResolution {
    if let Some(normalized) = backlog_directory.and_then(normalize_project_backlog_directory) {
        return BacklogDirectoryResolution {
            project_root: project_root.to_path_buf(),
            backlog_dir_name: Some(normalized.clone()),
            backlog_path: Some(project_root.join(&normalized)),
            config_path: Some(root_config_path.to_path_buf()),
            config_source: Some(ConfigLocation::Root),
            root_config_path: root_config_path.to_path_buf(),
            root_config_exists: true,
        };
    }
    if let Some(built_in) = resolve_built_in_backlog_directory(project_root) {
        return BacklogDirectoryResolution {
            project_root: project_root.to_path_buf(),
            backlog_dir_name: Some(built_in.name),
            backlog_path: Some(built_in.path),
            config_path: Some(root_config_path.to_path_buf()),
            config_source: Some(ConfigLocation::Root),
            root_config_path: root_config_path.to_path_buf(),
            root_config_exists: true,
        };
    }
    BacklogDirectoryResolution {
        project_root: project_root.to_path_buf(),
        backlog_dir_name: None,
        backlog_path: None,
        config_path: Some(root_config_path.to_path_buf()),
        config_source: Some(ConfigLocation::Root),
        root_config_path: root_config_path.to_path_buf(),
        root_config_exists: true,
    }
}

fn backlog_context_at(directory: &Path) -> bool {
    let resolution = resolve_backlog_directory(directory);
    resolution.config_path.is_some() || directory.join("backlog.json").is_file()
}

/// Finds the enclosing Backlog.md project root starting at a directory.
///
/// Walks ancestors first and falls back to Git's work-tree root so a
/// GIT_WORK_TREE outside the ancestry still resolves like upstream.
pub fn find_project_root(start_dir: &Path) -> Option<PathBuf> {
    let mut current = start_dir.to_path_buf();
    loop {
        if backlog_context_at(&current) {
            return Some(current);
        }
        let parent = current.parent()?.to_path_buf();
        if parent == current {
            break;
        }
        current = parent;
    }
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(start_dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let root = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if root.is_empty() {
        return None;
    }
    let root_path = PathBuf::from(root);
    if backlog_context_at(&root_path) {
        Some(root_path)
    } else {
        None
    }
}

/// Resolves the working directory used by commands, honoring --cwd and
/// BACKLOG_CWD exactly like upstream validation.
pub fn resolve_runtime_cwd(cwd_option: Option<&str>) -> Result<PathBuf, ProjectError> {
    let current = std::env::current_dir().map_err(|error| io_error(Path::new("."), error))?;
    if let Some(option) = cwd_option.map(str::trim).filter(|value| !value.is_empty()) {
        let candidate = absolute_path(&current, option);
        validate_directory(&candidate, "--cwd")?;
        return Ok(candidate);
    }
    if let Ok(env_value) = std::env::var("BACKLOG_CWD") {
        let trimmed = env_value.trim();
        if !trimmed.is_empty() {
            let candidate = absolute_path(&current, trimmed);
            validate_directory(&candidate, "BACKLOG_CWD")?;
            return Ok(candidate);
        }
    }
    Ok(current)
}

fn absolute_path(current: &Path, value: &str) -> PathBuf {
    let candidate = Path::new(value);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        current.join(candidate)
    };
    normalize_path(&joined)
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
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

fn validate_directory(path: &Path, source: &str) -> Result<(), ProjectError> {
    if path.is_dir() {
        Ok(())
    } else {
        Err(ProjectError::InvalidRuntimeCwd {
            source: source.to_string(),
            path: path.display().to_string(),
        })
    }
}

/// An opened project with migrated configuration and resolved paths.
#[derive(Debug, Clone)]
pub struct ProjectContext {
    /// Project root directory.
    pub root: PathBuf,
    /// Effective project-relative backlog directory name.
    pub backlog_dir_name: String,
    /// Absolute backlog directory path.
    pub backlog_path: PathBuf,
    /// Configuration file path.
    pub config_path: PathBuf,
    /// Configuration source (folder or root).
    pub config_source: ConfigLocation,
    /// Parsed configuration after schema/prefix migration.
    pub config: BacklogConfig,
    /// Whether the migration wrote the configuration back to disk.
    pub config_written: bool,
}

impl ProjectContext {
    /// Opens the project enclosing start_dir.
    pub fn open(start_dir: &Path) -> Result<Self, ProjectError> {
        let root = find_project_root(start_dir).ok_or(ProjectError::NotFound)?;
        let resolution = resolve_backlog_directory(&root);
        let config_path = resolution
            .config_path
            .clone()
            .ok_or(ProjectError::NotFound)?;
        if !file_exists(&config_path) {
            return Err(ProjectError::NotFound);
        }
        let config_source = resolution.config_source.unwrap_or(ConfigLocation::Folder);
        let backlog_dir_name = resolution
            .backlog_dir_name
            .clone()
            .unwrap_or_else(|| "backlog".to_string());
        let backlog_path = resolution
            .backlog_path
            .clone()
            .unwrap_or_else(|| root.join("backlog"));
        let content =
            fs::read_to_string(&config_path).map_err(|error| io_error(&config_path, error))?;
        let document = parse_config(&content, &config_path)?;
        let mut config = document.config;
        let mut dirty = false;
        if config.requires_schema_migration() {
            config = config.migrate();
            dirty = true;
        }
        if config.task_prefix.is_none() {
            config.task_prefix = Some("task".to_string());
            dirty = true;
        }
        if dirty {
            if config_source == ConfigLocation::Root {
                config.backlog_directory = Some(backlog_dir_name.clone());
            }
            let serialized = serialize_config(
                &config,
                Some(&content),
                config_source == ConfigLocation::Root,
            );
            fs::write(&config_path, serialized).map_err(|error| io_error(&config_path, error))?;
        }
        Ok(Self {
            root,
            backlog_dir_name,
            backlog_path,
            config_path,
            config_source,
            config,
            config_written: dirty,
        })
    }

    /// Opens the project selected by the runtime working directory.
    pub fn open_runtime(cwd_option: Option<&str>) -> Result<Self, ProjectError> {
        let cwd = resolve_runtime_cwd(cwd_option)?;
        Self::open(&cwd)
    }

    /// Persists the current configuration through the comment-preserving serializer.
    pub fn save_config(&mut self) -> Result<(), ProjectError> {
        let original = fs::read_to_string(&self.config_path).ok();
        let serialized = serialize_config(
            &self.config,
            original.as_deref(),
            self.config_source == ConfigLocation::Root,
        );
        if let Some(parent) = self.config_path.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
        }
        fs::write(&self.config_path, serialized)
            .map_err(|error| io_error(&self.config_path, error))?;
        Ok(())
    }

    /// Absolute tasks directory path.
    #[must_use]
    pub fn tasks_dir(&self) -> PathBuf {
        self.backlog_path.join("tasks")
    }

    /// Absolute archived tasks directory path.
    #[must_use]
    pub fn archived_tasks_dir(&self) -> PathBuf {
        self.backlog_path.join("archive").join("tasks")
    }

    /// Absolute drafts directory path.
    #[must_use]
    pub fn drafts_dir(&self) -> PathBuf {
        self.backlog_path.join("drafts")
    }

    /// Absolute archived drafts directory path.
    #[must_use]
    pub fn archived_drafts_dir(&self) -> PathBuf {
        self.backlog_path.join("archive").join("drafts")
    }
}

/// Options accepted by project initialization.
#[derive(Debug, Clone, Default)]
pub struct InitOptions {
    /// Project name.
    pub project_name: String,
    /// Requested project-relative backlog directory.
    pub backlog_directory: Option<String>,
    /// Requested configuration location.
    pub config_location: Option<ConfigLocation>,
    /// Custom task prefix (defaults to task).
    pub task_prefix: Option<String>,
    /// Initialize without Git integration.
    pub no_git: bool,
    /// Disable remote operations.
    pub include_remote: Option<bool>,
    /// Disable active branch checking.
    pub check_branches: Option<bool>,
    /// Active branch days.
    pub branch_days: Option<u32>,
    /// Bypass Git hooks.
    pub bypass_git_hooks: Option<bool>,
    /// Zero-padded ID digits.
    pub zero_padded_ids: Option<u32>,
    /// Default editor command.
    pub default_editor: Option<String>,
    /// Web UI port.
    pub web_port: Option<u16>,
    /// Auto-open browser flag.
    pub auto_open_browser: Option<bool>,
    /// Enable automatic Git commits after writes.
    pub auto_commit: Option<bool>,
    /// Definition of Done items written at initialization.
    pub definition_of_done: Option<Vec<String>>,
}

/// Result of creating a new local project layout.
#[derive(Debug, Clone)]
pub struct InitOutcome {
    /// Written configuration.
    pub config: BacklogConfig,
    /// Project-relative backlog directory name.
    pub backlog_dir_name: String,
    /// Absolute backlog directory path.
    pub backlog_path: PathBuf,
    /// Absolute configuration file path.
    pub config_path: PathBuf,
    /// Configuration location used.
    pub config_location: ConfigLocation,
    /// Serialized configuration file content.
    pub serialized_config: String,
}

/// Creates the Backlog.md directory layout and configuration without touching Git.
pub fn initialize_project(root: &Path, options: &InitOptions) -> Result<InitOutcome, ProjectError> {
    let normalized = match &options.backlog_directory {
        Some(value) => Some(
            normalize_project_backlog_directory(value)
                .ok_or(ProjectError::InvalidBacklogDirectory)?,
        ),
        None => None,
    };
    let inferred_custom = normalized
        .as_deref()
        .is_some_and(|value| value != "backlog" && value != ".backlog");
    let config_location = options.config_location.unwrap_or(if inferred_custom {
        ConfigLocation::Root
    } else {
        ConfigLocation::Folder
    });
    if inferred_custom && config_location != ConfigLocation::Root {
        return Err(ProjectError::CustomBacklogDirectoryRequiresRootConfig);
    }
    let backlog_dir_name = normalized.unwrap_or_else(|| "backlog".to_string());
    let backlog_path = root.join(&backlog_dir_name);
    for subdirectory in [
        "archive/drafts",
        "archive/milestones",
        "archive/tasks",
        "decisions",
        "docs",
        "drafts",
        "milestones",
        "tasks",
    ] {
        let dir = backlog_path.join(subdirectory);
        fs::create_dir_all(&dir).map_err(|error| io_error(&dir, error))?;
    }
    let default_editor = options
        .default_editor
        .clone()
        .or_else(|| {
            std::env::var("EDITOR")
                .ok()
                .filter(|value| !value.is_empty())
        })
        .or_else(|| {
            std::env::var("VISUAL")
                .ok()
                .filter(|value| !value.is_empty())
        });
    let check_branches = if options.no_git {
        false
    } else {
        options.check_branches.unwrap_or(true)
    };
    let remote_operations = if options.no_git {
        false
    } else {
        options.include_remote.unwrap_or(true)
    };
    let auto_commit = if options.no_git {
        false
    } else {
        options.auto_commit.unwrap_or(false)
    };
    let config = BacklogConfig {
        project_name: options.project_name.clone(),
        default_assignee: None,
        default_reporter: None,
        default_status: Some("To Do".to_string()),
        statuses: ["To Do", "In Progress", "Done"]
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        decision_statuses: None,
        labels: Vec::new(),
        task_types: None,
        priorities: None,
        projects: None,
        definition_of_done: options.definition_of_done.clone(),
        date_format: "yyyy-mm-dd".to_string(),
        max_column_width: Some(ConfigNumber::Int(20)),
        default_editor,
        auto_open_browser: Some(options.auto_open_browser.unwrap_or(true)),
        hide_empty_columns: None,
        default_port: Some(ConfigNumber::Int(i64::from(
            options.web_port.unwrap_or(6420),
        ))),
        browser_hostname: Some("127.0.0.1".to_string()),
        remote_operations: Some(remote_operations),
        auto_commit: Some(auto_commit),
        filesystem_only: Some(options.no_git),
        zero_padded_ids: options
            .zero_padded_ids
            .filter(|digits| *digits > 0)
            .map(|digits| ConfigNumber::Int(i64::from(digits))),
        bypass_git_hooks: Some(if options.no_git {
            false
        } else {
            options.bypass_git_hooks.unwrap_or(false)
        }),
        check_active_branches: Some(check_branches),
        active_branch_days: Some(ConfigNumber::Int(i64::from(
            options.branch_days.unwrap_or(30),
        ))),
        on_status_change: None,
        task_prefix: Some(
            options
                .task_prefix
                .clone()
                .unwrap_or_else(|| "task".to_string()),
        ),
        backlog_directory: if config_location == ConfigLocation::Root {
            Some(backlog_dir_name.clone())
        } else {
            None
        },
    };
    let config_path = if config_location == ConfigLocation::Root {
        root.join("backlog.config.yml")
    } else {
        backlog_path.join("config.yml")
    };
    let serialized_config =
        serialize_config(&config, None, config_location == ConfigLocation::Root);
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
    }
    fs::write(&config_path, &serialized_config).map_err(|error| io_error(&config_path, error))?;
    Ok(InitOutcome {
        config,
        backlog_dir_name,
        backlog_path,
        config_path,
        config_location,
        serialized_config,
    })
}

/// Returns whether start_dir or one of its ancestors contains Git metadata.
#[must_use]
pub fn has_git_repository(start_dir: &Path) -> bool {
    let mut current = start_dir.to_path_buf();
    loop {
        if current.join(".git").exists() {
            return true;
        }
        let Some(parent) = current.parent() else {
            return false;
        };
        if parent == current {
            return false;
        }
        current = parent.to_path_buf();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_and_rejects_backlog_directories() {
        assert_eq!(
            normalize_project_backlog_directory(" .backlog/ "),
            Some(".backlog".to_string())
        );
        assert_eq!(
            normalize_project_backlog_directory("work/board/"),
            Some("work/board".to_string())
        );
        assert_eq!(normalize_project_backlog_directory("../escape"), None);
        assert_eq!(normalize_project_backlog_directory("/abs/path"), None);
        assert_eq!(normalize_project_backlog_directory("."), None);
    }

    #[test]
    fn resolution_prefers_backlog_over_hidden() {
        let base = std::env::temp_dir().join(format!("hb-discovery-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("backlog/tasks")).unwrap();
        fs::create_dir_all(base.join(".backlog/tasks")).unwrap();
        fs::write(base.join("backlog/config.yml"), "project_name: \"A\"\n").unwrap();
        fs::write(base.join(".backlog/config.yml"), "project_name: \"B\"\n").unwrap();
        let resolution = resolve_backlog_directory(&base);
        assert_eq!(resolution.backlog_dir_name.as_deref(), Some("backlog"));
        assert_eq!(resolution.config_source, Some(ConfigLocation::Folder));
        let _ = fs::remove_dir_all(&base);
    }
}
