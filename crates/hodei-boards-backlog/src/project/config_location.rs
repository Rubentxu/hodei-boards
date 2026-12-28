//! Project configuration location: backlog directory normalization,
//! root/folder config metadata and backlog directory resolution.
//! Discovery (`super::discovery`) consumes the resolution built
//! here; shared path helpers stay in the facade.

use std::fs;
use std::path::{Path, PathBuf};

use super::{directory_exists, file_exists};

/// Where the project configuration file lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigLocation {
    /// config.yml inside the backlog folder.
    Folder,
    /// backlog.config.yml at the project root.
    Root,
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
