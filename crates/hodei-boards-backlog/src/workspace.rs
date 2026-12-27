//! Workspace manifest reading, per-operation project selection and
//! workspace-owned records.
//!
//! A workspace manifest (`backlog-workspace.yml`) names independent project
//! checkouts by key. Reading the manifest never creates directories and
//! never opens a project for writing: each entry resolves to an absolute
//! checkout path plus an optional display name, and entries that cannot be
//! read keep their reason in `error` while the remaining entries stay
//! listable. Two keys must never resolve to the same project data
//! directory, whether through a symlink, a shared configured folder or a
//! folder that does not exist yet.
//!
//! Selection is always explicit per operation: a caller passes the
//! manifest and a project key and receives the one checkout that key
//! names. Nothing here mutates a process-wide current project.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use crate::config::DEFAULT_STATUSES;
use crate::project::{
    normalize_project_backlog_directory, resolve_backlog_directory, BacklogDirectoryResolution,
};

/// Default workspace manifest file name.
pub const DEFAULT_WORKSPACE_FILE: &str = "backlog-workspace.yml";

/// Optional locator file naming a non-default manifest beside it.
pub const WORKSPACE_LOCATOR_FILE: &str = ".backlog-workspace";

/// One project entry of a workspace manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceProject {
    /// Project key as written in the manifest.
    pub id: String,
    /// Absolute checkout path, symlink-resolved when the path exists.
    pub path: PathBuf,
    /// Display name from the manifest, when given.
    pub name: Option<String>,
    /// Why this entry cannot be read, when it cannot.
    pub error: Option<String>,
}

/// A parsed workspace manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceFile {
    /// Project entries in manifest order.
    pub projects: Vec<WorkspaceProject>,
    /// Workspace records folder relative to the manifest folder.
    pub records_directory: String,
}

/// Where a workspace context was found from a directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BacklogContext {
    /// A single project root.
    Project(PathBuf),
    /// A workspace manifest file.
    Workspace(PathBuf),
}

/// Resolved location of the workspace-owned records store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRecordLocation {
    /// Folder holding the manifest.
    pub root: PathBuf,
    /// Records folder name relative to the root.
    pub records_directory: String,
    /// Project entries in manifest order.
    pub projects: Vec<WorkspaceProject>,
}

/// Counts of active tasks grouped by configured status, in configured order.
pub type StatusCounts = Vec<(String, u64)>;

/// Read-only summary of one workspace project for listings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceProjectSummary {
    /// Project key.
    pub id: String,
    /// Display name: manifest name, configured name, or the key.
    pub name: String,
    /// Absolute checkout path.
    pub path: PathBuf,
    /// Configured task ID prefix.
    pub task_prefix: Option<String>,
    /// Active task counts by status.
    pub status_counts: Option<StatusCounts>,
    /// Why the project could not be read.
    pub error: Option<String>,
}

/// Formats an IO failure the way the pinned runtime reports it.
fn node_io_message(operation: &str, path: &Path, error: &std::io::Error) -> String {
    let (code, text) = match error.kind() {
        std::io::ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
        std::io::ErrorKind::NotADirectory => ("ENOTDIR", "not a directory"),
        std::io::ErrorKind::PermissionDenied => ("EACCES", "permission denied"),
        std::io::ErrorKind::AlreadyExists => ("EEXIST", "file already exists"),
        _ => ("EIO", "input/output error"),
    };
    format!("{code}: {text}, {operation} '{}'", path.display())
}

/// Lexically resolves `.` and `..` segments without touching the filesystem.
fn resolve_lexical(base: &Path, value: &str) -> PathBuf {
    let candidate = Path::new(value);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        base.join(candidate)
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

/// Identity of a directory that may not exist yet: the nearest existing
/// ancestor contributes its device and inode, the missing tail its names.
fn directory_identity(path: &Path) -> Result<String, String> {
    match fs::metadata(path) {
        Ok(metadata) => {
            if !metadata.is_dir() {
                return Err(format!("Not a project directory: {}", path.display()));
            }
            Ok(format!("{}:{}", metadata.dev(), metadata.ino()))
        }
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
            Ok(format!("{}/{}", directory_identity(parent)?, name))
        }
    }
}

/// One node of the manifest subset this reader understands.
///
/// The manifest grammar is deliberately narrow: text keys and values,
/// block and flow mappings, and sequences only so they can be rejected
/// where a mapping belongs. Scalar spelling is preserved verbatim, so a
/// key written as `123` or `true` stays the string it was written as.
#[derive(Debug, Clone, PartialEq)]
enum YamlNode {
    Scalar(String),
    Map(Vec<(String, YamlNode)>),
    Seq(Vec<YamlNode>),
}

impl YamlNode {
    fn get(&self, key: &str) -> Option<&YamlNode> {
        match self {
            YamlNode::Map(entries) => entries
                .iter()
                .find(|(entry_key, _)| entry_key == key)
                .map(|(_, value)| value),
            _ => None,
        }
    }

    fn as_scalar(&self) -> Option<&str> {
        match self {
            YamlNode::Scalar(value) => Some(value),
            _ => None,
        }
    }
}

struct YamlLine {
    raw: String,
    number: usize,
}

fn strip_comment(line: &str) -> String {
    let mut in_single = false;
    let mut in_double = false;
    let mut previous = ' ';
    let mut escaped = false;
    for (index, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else if ch == '"'
            && (previous == ' ' || previous == ':' || previous == '{' || previous == ',')
        {
            in_double = true;
        } else if ch == '\''
            && (previous == ' ' || previous == ':' || previous == '{' || previous == ',')
        {
            in_single = true;
        } else if ch == '#' && (index == 0 || previous == ' ' || previous == '\t') {
            return line[..index].trim_end().to_string();
        }
        previous = ch;
    }
    line.to_string()
}

fn duplicate_key_error(lines: &[YamlLine], line_index: usize, column: usize) -> String {
    let mut snippet: Vec<String> = Vec::new();
    let start = line_index.saturating_sub(1);
    for line in &lines[start..=line_index.min(lines.len() - 1)] {
        snippet.push(line.raw.clone());
    }
    let caret = format!("{}^", " ".repeat(column.saturating_sub(1)));
    format!(
        "Map keys must be unique at line {}, column {}:\n\n{}\n{}",
        lines[line_index].number,
        column,
        snippet.join("\n"),
        caret
    )
}

/// Parses a quoted scalar starting at `start`, returning the value and the
/// index just past the closing quote.
fn parse_quoted(text: &str, start: usize) -> Result<(String, usize), String> {
    let bytes = text.as_bytes();
    let quote = bytes[start] as char;
    let mut value = String::new();
    let mut index = start + 1;
    while index < bytes.len() {
        let ch = bytes[index] as char;
        if quote == '"' && ch == '\\' {
            index += 1;
            if index >= bytes.len() {
                break;
            }
            match bytes[index] as char {
                'n' => value.push('\n'),
                't' => value.push('\t'),
                'r' => value.push('\r'),
                other => value.push(other),
            }
            index += 1;
            continue;
        }
        if ch == quote {
            if quote == '\'' && bytes.get(index + 1) == Some(&b'\'') {
                value.push('\'');
                index += 2;
                continue;
            }
            return Ok((value, index + 1));
        }
        // Copy one UTF-8 character faithfully.
        let next = text[index..]
            .char_indices()
            .nth(1)
            .map(|(offset, _)| offset)
            .unwrap_or(1);
        value.push_str(&text[index..index + next]);
        index += next;
    }
    Err("unterminated quoted scalar".to_string())
}

/// Parses one flow value (scalar, mapping or sequence) from `text`,
/// returning the node and the index just past it. `column_base` is the
/// 1-based column of `text[0]` in its source line, for duplicate errors.
fn parse_flow(
    text: &str,
    start: usize,
    base: &(usize, usize),
    lines: &[YamlLine],
    line_index: usize,
) -> Result<(YamlNode, usize), String> {
    let bytes = text.as_bytes();
    let mut index = start;
    while index < bytes.len() && (bytes[index] == b' ' || bytes[index] == b'\t') {
        index += 1;
    }
    if index >= bytes.len() {
        return Ok((YamlNode::Scalar(String::new()), index));
    }
    match bytes[index] {
        b'"' | b'\'' => {
            let (value, next) = parse_quoted(text, index)?;
            Ok((YamlNode::Scalar(value), next))
        }
        b'{' => {
            index += 1;
            let mut entries: Vec<(String, YamlNode)> = Vec::new();
            let mut seen: HashSet<String> = HashSet::new();
            loop {
                while index < bytes.len() && (bytes[index] == b' ' || bytes[index] == b'\t') {
                    index += 1;
                }
                if index < bytes.len() && bytes[index] == b'}' {
                    return Ok((YamlNode::Map(entries), index + 1));
                }
                if index >= bytes.len() {
                    return Err("unterminated flow mapping".to_string());
                }
                let key_start = index;
                let key = if bytes[index] == b'"' || bytes[index] == b'\'' {
                    let (value, next) = parse_quoted(text, index)?;
                    index = next;
                    value
                } else {
                    let from = index;
                    while index < bytes.len()
                        && bytes[index] != b':'
                        && bytes[index] != b','
                        && bytes[index] != b'}'
                    {
                        index += 1;
                    }
                    text[from..index].trim().to_string()
                };
                if !seen.insert(key.clone()) {
                    return Err(duplicate_key_error(lines, line_index, base.1 + key_start));
                }
                while index < bytes.len() && (bytes[index] == b' ' || bytes[index] == b'\t') {
                    index += 1;
                }
                if index >= bytes.len() || bytes[index] != b':' {
                    return Err("expected ':' in flow mapping".to_string());
                }
                index += 1;
                let (value, next) = parse_flow_value(text, index, base, lines, line_index)?;
                index = next;
                entries.push((key, value));
                while index < bytes.len() && (bytes[index] == b' ' || bytes[index] == b'\t') {
                    index += 1;
                }
                if index < bytes.len() && bytes[index] == b',' {
                    index += 1;
                    continue;
                }
                if index < bytes.len() && bytes[index] == b'}' {
                    return Ok((YamlNode::Map(entries), index + 1));
                }
                return Err("unterminated flow mapping".to_string());
            }
        }
        b'[' => {
            index += 1;
            let mut items = Vec::new();
            loop {
                while index < bytes.len() && (bytes[index] == b' ' || bytes[index] == b'\t') {
                    index += 1;
                }
                if index < bytes.len() && bytes[index] == b']' {
                    return Ok((YamlNode::Seq(items), index + 1));
                }
                let (value, next) = parse_flow_value(text, index, base, lines, line_index)?;
                index = next;
                items.push(value);
                while index < bytes.len() && (bytes[index] == b' ' || bytes[index] == b'\t') {
                    index += 1;
                }
                if index < bytes.len() && bytes[index] == b',' {
                    index += 1;
                    continue;
                }
                if index < bytes.len() && bytes[index] == b']' {
                    return Ok((YamlNode::Seq(items), index + 1));
                }
                return Err("unterminated flow sequence".to_string());
            }
        }
        _ => {
            let from = index;
            while index < bytes.len()
                && bytes[index] != b','
                && bytes[index] != b'}'
                && bytes[index] != b']'
            {
                index += 1;
            }
            Ok((
                YamlNode::Scalar(text[from..index].trim().to_string()),
                index,
            ))
        }
    }
}

/// Parses a value after a flow mapping colon, where a plain scalar ends
/// at the next flow separator.
fn parse_flow_value(
    text: &str,
    start: usize,
    base: &(usize, usize),
    lines: &[YamlLine],
    line_index: usize,
) -> Result<(YamlNode, usize), String> {
    parse_flow(text, start, base, lines, line_index)
}

/// Leading indentation width and comment-stripped content of one line.
fn line_shape(raw: &str) -> (usize, String) {
    let stripped = strip_comment(raw);
    let indent = stripped.len() - stripped.trim_start_matches([' ', '\t']).len();
    (indent, stripped.trim_start().to_string())
}

fn skip_blank(lines: &[YamlLine], mut position: usize) -> usize {
    while position < lines.len() {
        let (_, content) = line_shape(&lines[position].raw);
        if content.is_empty() || content == "---" {
            position += 1;
            continue;
        }
        break;
    }
    position
}

/// Splits one block mapping line into key and the byte index of its value.
fn split_key(content: &str) -> Result<(String, usize), String> {
    if content.starts_with('"') || content.starts_with('\'') {
        let (key, next) = parse_quoted(content, 0)?;
        let rest = &content[next..];
        let trimmed = rest.trim_start_matches([' ', '\t']);
        if let Some(after) = trimmed.strip_prefix(':') {
            let value_index = content.len() - after.len();
            return Ok((key, value_index));
        }
        return Err("expected ':' after quoted key".to_string());
    }
    let bytes = content.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b':'
            && (index + 1 == bytes.len() || bytes[index + 1] == b' ' || bytes[index + 1] == b'\t')
        {
            return Ok((content[..index].trim().to_string(), index + 1));
        }
        index += 1;
    }
    Err("expected a mapping key".to_string())
}

fn parse_block(
    lines: &[YamlLine],
    start: usize,
    min_indent: usize,
) -> Result<(YamlNode, usize), String> {
    let position = skip_blank(lines, start);
    if position >= lines.len() {
        return Ok((YamlNode::Scalar(String::new()), position));
    }
    let (indent, content) = line_shape(&lines[position].raw);
    if indent < min_indent || content == "..." {
        return Ok((YamlNode::Scalar(String::new()), position));
    }
    if content == "-" || content.starts_with("- ") {
        let mut items = Vec::new();
        let mut cursor = position;
        while cursor < lines.len() {
            let (item_indent, item_content) = line_shape(&lines[cursor].raw);
            if item_indent != indent || !(item_content == "-" || item_content.starts_with("- ")) {
                break;
            }
            let rest = item_content[1..].trim_start();
            if rest.is_empty() {
                let (node, next) = parse_block(lines, cursor + 1, indent + 1)?;
                items.push(node);
                cursor = next;
            } else {
                let stripped = strip_comment(&lines[cursor].raw);
                let value_start = stripped.len() - rest.len();
                let (node, _) = parse_flow(&stripped, value_start, &(0, 1), lines, cursor)?;
                items.push(node);
                cursor += 1;
            }
        }
        return Ok((YamlNode::Seq(items), cursor));
    }
    let mut entries: Vec<(String, YamlNode)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut cursor = position;
    while cursor < lines.len() {
        let probe = skip_blank(lines, cursor);
        if probe >= lines.len() {
            cursor = probe;
            break;
        }
        let (line_indent, content) = line_shape(&lines[probe].raw);
        if line_indent < indent {
            cursor = probe;
            break;
        }
        if line_indent > indent {
            return Err(format!("bad indentation at line {}", lines[probe].number));
        }
        if content == "..." {
            cursor = probe;
            break;
        }
        let (key, value_index) = split_key(&content)
            .map_err(|_| format!("expected a mapping key at line {}", lines[probe].number))?;
        if !seen.insert(key.clone()) {
            return Err(duplicate_key_error(lines, probe, indent + 1));
        }
        let stripped = strip_comment(&lines[probe].raw);
        let absolute_value = indent + value_index;
        let value_text = stripped[absolute_value.min(stripped.len())..].trim_start();
        if value_text.is_empty() {
            let (node, next) = parse_block(lines, probe + 1, indent + 1)?;
            entries.push((key, node));
            cursor = next;
        } else {
            let value_start = stripped.len() - value_text.len();
            let (node, _) = parse_flow(&stripped, value_start, &(0, 1), lines, probe)?;
            entries.push((key, node));
            cursor = probe + 1;
        }
    }
    Ok((YamlNode::Map(entries), cursor))
}

/// Parses the manifest subset into a node tree.
fn parse_yaml_document(text: &str) -> Result<YamlNode, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines: Vec<YamlLine> = text
        .lines()
        .enumerate()
        .map(|(index, raw)| YamlLine {
            raw: raw.trim_end_matches('\r').to_string(),
            number: index + 1,
        })
        .collect();
    let (node, _) = parse_block(&lines, 0, 0)?;
    Ok(node)
}

fn valid_project_key(id: &str) -> bool {
    let mut chars = id.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

/// Reads and validates a workspace manifest.
///
/// Manifest-level mistakes (unreadable YAML, a missing projects mapping,
/// an invalid key, a project without a path, a records folder that is not
/// relative) are errors. A project whose checkout cannot be read keeps
/// its reason in `error` so one bad entry never hides the healthy ones.
pub fn read_workspace_file(file_path: &Path) -> Result<WorkspaceFile, String> {
    let contents = fs::read_to_string(file_path)
        .map_err(|error| node_io_message("open", file_path, &error))?;
    let document = parse_yaml_document(&contents)
        .map_err(|message| format!("Invalid workspace file {}: {message}", file_path.display()))?;
    let projects_node = match document.get("projects") {
        Some(node @ YamlNode::Map(_)) => node.clone(),
        _ => {
            return Err(format!(
                "Invalid workspace file {}: expected a projects mapping with one key per project.",
                file_path.display()
            ))
        }
    };
    let records_directory = match document.get("backlog_directory") {
        None => "backlog".to_string(),
        Some(node) => {
            let normalized = node
                .as_scalar()
                .and_then(|value| normalize_project_backlog_directory(&value.replace('\\', "/")));
            match normalized {
                Some(directory) => directory,
                None => {
                    return Err(format!(
                        "Invalid workspace file {}: backlog_directory must be a folder relative to the workspace file.",
                        file_path.display()
                    ))
                }
            }
        }
    };
    let YamlNode::Map(entries) = projects_node else {
        unreachable!("projects node checked as a mapping above");
    };
    let manifest_dir = file_path.parent().unwrap_or_else(|| Path::new("."));
    let mut projects: Vec<WorkspaceProject> = Vec::new();
    let mut identities: Vec<(String, String)> = Vec::new();
    for (id, entry) in &entries {
        if !valid_project_key(id) {
            return Err(format!(
                "Invalid workspace file {}: project keys must start with a letter or digit and contain only letters, digits, underscores or hyphens.",
                file_path.display()
            ));
        }
        let path_value = entry.get("path").and_then(YamlNode::as_scalar);
        let path_text = match path_value {
            Some(value) if !value.trim().is_empty() => value.to_string(),
            _ => {
                return Err(format!(
                    "Invalid workspace file {}: project \"{id}\" needs a path.",
                    file_path.display()
                ))
            }
        };
        let name = match entry.get("name") {
            None => None,
            Some(node) => match node.as_scalar() {
                Some(value) if !value.trim().is_empty() => Some(value.to_string()),
                _ => {
                    return Err(format!(
                        "Invalid workspace file {}: the name for project \"{id}\" must be a non-empty string.",
                        file_path.display()
                    ))
                }
            },
        };
        let resolved = resolve_lexical(manifest_dir, &path_text);
        let mut project = WorkspaceProject {
            id: id.clone(),
            path: resolved.clone(),
            name,
            error: None,
        };
        let identity = (|| -> Result<String, String> {
            let canonical = fs::canonicalize(&resolved)
                .map_err(|error| node_io_message("lstat", &resolved, &error))?;
            project.path = canonical;
            let data_directory: PathBuf = resolve_backlog_directory(&project.path)
                .backlog_path
                .unwrap_or_else(|| project.path.clone());
            directory_identity(&data_directory)
        })();
        match identity {
            Err(message) => project.error = Some(message),
            Ok(identity) => {
                if let Some((first_id, _)) = identities.iter().find(|(_, seen)| *seen == identity) {
                    let first_id = first_id.clone();
                    if let Some(first) = projects.iter_mut().find(|entry| entry.id == first_id) {
                        first.error.get_or_insert_with(|| {
                            format!("Same project data directory as \"{id}\".")
                        });
                    }
                    project.error = Some(format!("Same project data directory as \"{first_id}\"."));
                } else {
                    identities.push((id.clone(), identity));
                }
            }
        }
        projects.push(project);
    }
    Ok(WorkspaceFile {
        projects,
        records_directory,
    })
}

/// Reads only the project entries of a workspace manifest.
pub fn read_workspace_projects(file_path: &Path) -> Result<Vec<WorkspaceProject>, String> {
    read_workspace_file(file_path).map(|file| file.projects)
}

/// Selects the one checkout named by a project key.
///
/// The key, never an ancestor or a display name, chooses the project.
pub fn require_workspace_project(
    projects: &[WorkspaceProject],
    project_id: &str,
) -> Result<WorkspaceProject, String> {
    let project = projects
        .iter()
        .find(|entry| entry.id == project_id)
        .ok_or_else(|| {
            format!(
                "Unknown workspace project \"{project_id}\". Run backlog workspace list to see the project keys."
            )
        })?;
    if let Some(error) = &project.error {
        return Err(format!("Workspace project \"{project_id}\": {error}"));
    }
    if resolve_backlog_directory(&project.path)
        .config_path
        .is_none()
    {
        return Err(format!(
            "Workspace project \"{project_id}\" has no Backlog project configuration at {}.",
            project.path.display()
        ));
    }
    Ok(project.clone())
}

/// Reads the manifest and selects one project key from it.
pub fn select_workspace_project(
    workspace_file: &Path,
    project_id: &str,
) -> Result<WorkspaceProject, String> {
    let projects = read_workspace_projects(workspace_file)?;
    require_workspace_project(&projects, project_id)
}

fn absolute_lexical(path: &Path) -> PathBuf {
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

/// Failure of a decision promotion: the move was refused by a rule, or
/// it failed partway and may be recoverable by retrying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromotionError {
    /// A promotion rule refused the move before anything was written.
    Refused(String),
    /// The move failed after publication began; retrying recovers it.
    Failed(String),
}

impl std::fmt::Display for PromotionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PromotionError::Refused(message) | PromotionError::Failed(message) => {
                formatter.write_str(message)
            }
        }
    }
}

fn header_lines(text: &str) -> Vec<String> {
    text.split_inclusive('\n').map(str::to_string).collect()
}

fn is_header_delimiter(line: &str) -> bool {
    line.trim_end_matches(['\r', '\n']) == "---"
}

fn find_closing_header(lines: &[String]) -> Option<usize> {
    lines
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, line)| is_header_delimiter(line))
        .map(|(index, _)| index)
}

fn header_key_of(line: &str) -> Option<&str> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let (key, _) = trimmed.split_once(':')?;
    if key.is_empty() || key.starts_with(|ch: char| ch.is_whitespace()) {
        return None;
    }
    Some(key.trim())
}

fn plain_scalar_value(raw: &str) -> String {
    let value = raw.trim();
    if value.starts_with('"') || value.starts_with('\'') {
        if let Ok((parsed, _)) = parse_quoted(value, 0) {
            return parsed;
        }
    }
    value.to_string()
}

fn yaml_value_line(value: &str) -> String {
    let plain = !value.is_empty()
        && value == value.trim()
        && !value.contains(": ")
        && !value.contains(" #")
        && !value.starts_with(|ch: char| {
            matches!(
                ch,
                '"' | '\''
                    | '{'
                    | '}'
                    | '['
                    | ']'
                    | ','
                    | '#'
                    | '|'
                    | '>'
                    | '!'
                    | '&'
                    | '*'
                    | '-'
                    | '?'
            )
        });
    if plain {
        value.to_string()
    } else {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// Reads one frontmatter entry, joining indented continuation lines.
fn frontmatter_value(text: &str, key: &str) -> Option<String> {
    let lines = header_lines(text);
    if lines.first().is_none_or(|line| !is_header_delimiter(line)) {
        return None;
    }
    let closing = find_closing_header(&lines)?;
    let mut index = 1;
    while index < closing {
        if header_key_of(&lines[index]) == Some(key) {
            let (_, value) = lines[index]
                .trim_end_matches(['\r', '\n'])
                .split_once(':')?;
            let mut collected = vec![value.trim_start().to_string()];
            let mut next = index + 1;
            while next < closing && lines[next].starts_with(|ch: char| ch == ' ' || ch == '\t') {
                collected.push(lines[next].trim_end_matches(['\r', '\n']).to_string());
                next += 1;
            }
            return Some(collected.join("\n"));
        }
        index += 1;
    }
    None
}

/// Rewrites frontmatter entries in place, preserving every other line:
/// an existing entry is replaced where it stands, a new one is inserted
/// before the closing delimiter, and `None` removes the entry.
fn update_frontmatter(text: &str, updates: &[(&str, Option<Vec<String>>)]) -> String {
    let mut lines = header_lines(text);
    let newline = if lines.first().is_some_and(|line| line.ends_with("\r\n")) {
        "\r\n"
    } else {
        "\n"
    };
    for (key, replacement) in updates {
        let Some(mut closing) = find_closing_header(&lines) else {
            break;
        };
        let entry = (1..closing).find(|index| header_key_of(&lines[*index]) == Some(key));
        let rendered: Vec<String> = replacement
            .as_ref()
            .map(|rows| rows.iter().map(|row| format!("{row}{newline}")).collect())
            .unwrap_or_default();
        match entry {
            Some(start) => {
                let mut end = start + 1;
                while end < closing && lines[end].starts_with(|ch: char| ch == ' ' || ch == '\t') {
                    end += 1;
                }
                lines.splice(start..end, rendered);
            }
            None => {
                if replacement.is_some() {
                    lines.splice(closing..closing, rendered);
                    closing += 1;
                    let _ = closing;
                }
            }
        }
    }
    lines.concat()
}

/// Extracts the pending-promotion receipt (source hash and file) that a
/// half-finished move leaves in the workspace decision.
fn pending_receipt(text: &str) -> Option<(String, String)> {
    let raw = frontmatter_value(text, "promotion_pending")?;
    // Receipts appear either as a block mapping or inline flow mapping.
    let flattened = raw.replace('{', " ").replace('}', " ");
    let field = |name: &str| -> Option<String> {
        for segment in flattened.split(',') {
            let segment = segment.trim();
            if let Some(value) = segment.strip_prefix(name) {
                let value = value.trim().strip_prefix(':')?.trim();
                let value = plain_scalar_value(value);
                if !value.is_empty() {
                    return Some(value);
                }
            }
        }
        None
    };
    Some((field("sourceHash")?, field("sourceFile")?))
}

static TEMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(crate) fn write_atomic(path: &Path, content: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    }
    let counter = TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let tmp_name = format!(
        ".{}.tmp{}-{}",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::process::id(),
        counter
    );
    let tmp = path.with_file_name(tmp_name);
    fs::write(&tmp, content).map_err(|error| error.to_string())?;
    fs::rename(&tmp, path).map_err(|error| {
        let _ = fs::remove_file(&tmp);
        error.to_string()
    })
}

struct PendingReceipt {
    decision: crate::decisions::Decision,
    source_hash: String,
    source_file: String,
}

fn scan_pending_receipts(
    ws_store: &crate::decisions::DecisionStore,
    project_id: &str,
    decision_id: &str,
) -> Vec<PendingReceipt> {
    let mut receipts = Vec::new();
    for decision in ws_store.list_decisions().unwrap_or_default() {
        let matches = decision.source_project.as_deref() == Some(project_id)
            && decision
                .source_decision_id
                .as_deref()
                .is_some_and(|source| crate::decisions::decision_ids_equal(source, decision_id));
        if !matches {
            continue;
        }
        let Ok(text) = fs::read_to_string(ws_store.file_path(&decision)) else {
            continue;
        };
        if let Some((source_hash, source_file)) = pending_receipt(&text) {
            receipts.push(PendingReceipt {
                decision,
                source_hash,
                source_file,
            });
        }
    }
    receipts
}

/// Moves one active project decision into the workspace records store.
///
/// The workspace copy keeps `source_project` and `source_decision`
/// provenance and is published with a pending receipt before the project
/// copy is removed, so a process that stops mid-move leaves a receipt a
/// retry can finish without duplicating the decision.
pub fn promote_workspace_decision(
    workspace_file: &Path,
    project_id: &str,
    decision_id: &str,
    expected_project_path: Option<&Path>,
) -> Result<crate::decisions::Decision, PromotionError> {
    let location = workspace_record_location(workspace_file).map_err(PromotionError::Failed)?;
    let entry = require_workspace_project(&location.projects, project_id)
        .map_err(PromotionError::Failed)?;
    if let Some(expected) = expected_project_path {
        if expected != entry.path {
            return Err(PromotionError::Refused(format!(
                "Project {project_id} now points to a different checkout. Reopen the workspace before moving its decision."
            )));
        }
    }
    let project_ctx = crate::project::ProjectContext::open(&entry.path)
        .map_err(|error| PromotionError::Failed(error.to_string()))?;
    let project_store = crate::decisions::DecisionStore::from_project(&project_ctx);
    let ws_backlog_path = location.root.join(&location.records_directory);
    let ws_store = crate::decisions::DecisionStore::from_roots(
        &location.root,
        &location.records_directory,
        &ws_backlog_path,
    );
    let failed = |message: String| PromotionError::Failed(message);
    let _project_create = project_store
        .lock_create()
        .map_err(|error| failed(error.to_string()))?;
    let _project_record = crate::locks::acquire_content_record_lock(
        &project_ctx.backlog_path,
        "decision",
        decision_id,
    )
    .map_err(|error| failed(error.to_string()))?;
    let _workspace_create = ws_store
        .lock_create()
        .map_err(|error| failed(error.to_string()))?;

    let source = project_store
        .get_decision(decision_id)
        .map_err(|error| failed(error.to_string()))?;
    if source.as_ref().is_some_and(|decision| decision.archived) {
        return Err(PromotionError::Refused(format!(
            "No active decision {decision_id} in {project_id}."
        )));
    }
    if let Some(record) = &source {
        if let Some(replacement) = record
            .superseded_by
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            return Err(PromotionError::Refused(format!(
                "Project decision {} names {replacement} as its replacement. In project {project_id}, clear its link with backlog decision edit <id> --superseded-by \"\". If both decisions move to this workspace, link them again using their workspace IDs.",
                record.id
            )));
        }
        if let Some(origin) = &record.source_question {
            let prefix = project_ctx.config.task_prefix.as_deref().unwrap_or("task");
            let tasks = crate::task::load_tasks(&project_ctx).unwrap_or_default();
            let pending = tasks
                .iter()
                .find(|task| crate::task::task_ids_equal(&task.id, &origin.task_id, prefix))
                .and_then(|task| {
                    task.questions
                        .iter()
                        .find(|question| question.index == origin.index)
                })
                .and_then(|question| question.pending_decision_id.clone());
            if let Some(pending_id) = pending {
                if crate::decisions::decision_ids_equal(&pending_id, &record.id) {
                    return Err(PromotionError::Refused(format!(
                        "Finish promoting {} Q{} to its project decision before moving {} to the workspace.",
                        origin.task_id, origin.index, record.id
                    )));
                }
            }
        }
    }
    let mut candidates = project_store
        .list_decisions()
        .map_err(|error| failed(error.to_string()))?;
    candidates.extend(project_store.list_archived_decisions().unwrap_or_default());
    if let Some(referring) = candidates.iter().find(|decision| {
        decision
            .superseded_by
            .as_deref()
            .is_some_and(|value| crate::decisions::decision_ids_equal(value, decision_id))
    }) {
        let remedy = if referring.archived {
            "Restore the archived decision, then clear or change"
        } else {
            "Clear or change"
        };
        return Err(PromotionError::Refused(format!(
            "Project decision {} names {decision_id} as its replacement. {remedy} its superseded_by before moving {decision_id}.",
            referring.id
        )));
    }

    let receipts = scan_pending_receipts(&ws_store, project_id, decision_id);
    if receipts.len() > 1 {
        return Err(PromotionError::Refused(format!(
            "Multiple workspace files claim an unfinished promotion of {project_id}/{decision_id}. Review the files before continuing."
        )));
    }
    let pending = receipts.into_iter().next();
    if source.is_none() && pending.is_none() {
        return Err(PromotionError::Refused(format!(
            "No active decision {decision_id} in {project_id}."
        )));
    }
    let ws_id = match &pending {
        Some(receipt) => receipt.decision.id.clone(),
        None => ws_store
            .allocate_next_id()
            .map_err(|error| failed(error.to_string()))?,
    };
    let _workspace_record =
        crate::locks::acquire_content_record_lock(&ws_backlog_path, "decision", &ws_id)
            .map_err(|error| failed(error.to_string()))?;
    let commit_removal = crate::git_write::auto_commit_enabled(&project_ctx);
    let from_path = source
        .as_ref()
        .map(|record| project_store.file_path(record));
    let bytes = match &from_path {
        Some(path) => {
            Some(fs::read(path).map_err(|error| failed(node_io_message("open", path, &error)))?)
        }
        None => None,
    };
    let source_hash = bytes.as_ref().map(|data| crate::locks::sha256_hex(data));
    let (target_path, published) = if let Some(receipt) = &pending {
        if let (Some(hash), Some(_)) = (&source_hash, &source) {
            if receipt.source_hash != *hash {
                return Err(PromotionError::Failed(format!(
                    "The project decision changed after promotion began. Compare it with workspace {ws_id} before finishing the move."
                )));
            }
        }
        let target = ws_store.file_path(&receipt.decision);
        let text = fs::read_to_string(&target)
            .map_err(|error| failed(node_io_message("open", &target, &error)))?;
        (target, text)
    } else {
        let record = source.clone().expect("source checked with pending above");
        let from = from_path.clone().expect("source file checked above");
        let original = String::from_utf8(bytes.clone().unwrap_or_default()).map_err(|_| {
            failed(format!(
                "Decision {} has no readable front matter.",
                record.id
            ))
        })?;
        if find_closing_header(&header_lines(&original)).is_none() {
            return Err(PromotionError::Failed(format!(
                "Decision {} has no readable front matter.",
                record.id
            )));
        }
        let source_file = from
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let hash = source_hash.clone().unwrap_or_default();
        let published = update_frontmatter(
            &original,
            &[
                ("id", Some(vec![format!("id: {}", yaml_value_line(&ws_id))])),
                (
                    "source_project",
                    Some(vec![format!(
                        "source_project: {}",
                        yaml_value_line(project_id)
                    )]),
                ),
                (
                    "source_decision",
                    Some(vec![format!(
                        "source_decision: {}",
                        yaml_value_line(&record.id)
                    )]),
                ),
                (
                    "promotion_pending",
                    Some(vec![
                        "promotion_pending:".to_string(),
                        format!("  sourceHash: {}", yaml_value_line(&hash)),
                        format!("  sourceFile: {}", yaml_value_line(&source_file)),
                    ]),
                ),
            ],
        );
        let name = format!(
            "{} - {}.md",
            ws_id,
            crate::mutate::sanitize_filename(&record.title)
        );
        let target = ws_store.decisions_dir().join(name);
        write_atomic(&target, &published).map_err(PromotionError::Failed)?;
        (target, published)
    };
    if let (Some(from), Some(expected_bytes)) = (&from_path, &bytes) {
        let unchanged = fs::read(from).is_ok_and(|current| current == *expected_bytes);
        if !unchanged {
            if pending.is_none() {
                let _ = fs::remove_file(&target_path);
            }
            return Err(PromotionError::Failed(
                "The project decision changed during promotion. Try again.".to_string(),
            ));
        }
        if let Err(error) = fs::remove_file(from) {
            if pending.is_none() {
                let _ = fs::remove_file(&target_path);
            }
            return Err(PromotionError::Failed(error.to_string()));
        }
    }
    let mut moved =
        crate::decisions::parse_decision(&published).map_err(|error| failed(error.to_string()))?;
    moved.path = target_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if commit_removal {
        let source_file = pending
            .as_ref()
            .map(|receipt| receipt.source_file.clone())
            .or_else(|| {
                from_path.as_ref().and_then(|from| {
                    from.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                })
            })
            .unwrap_or_default();
        let old_path = project_store.decisions_dir().join(&source_file);
        let step = (|| -> Result<(), String> {
            crate::git_write::stage_add_file(&project_ctx, &old_path)
                .map_err(|error| error.to_string())?;
            crate::git_write::commit_files(
                &project_ctx,
                &format!("backlog: Move {decision_id} to workspace as {}", moved.id),
                &[old_path],
            )
            .map_err(|error| error.to_string())
        })();
        if step.is_err() {
            return Err(PromotionError::Failed(format!(
                "Moved {decision_id} to workspace {}, but its deletion could not be committed in {project_id}. Retry the promotion to finish.",
                moved.id
            )));
        }
    }
    let published_now = fs::read_to_string(&target_path)
        .map_err(|error| failed(node_io_message("open", &target_path, &error)))?;
    let finished = update_frontmatter(&published_now, &[("promotion_pending", None)]);
    write_atomic(&target_path, &finished).map_err(PromotionError::Failed)?;
    let mut result =
        crate::decisions::parse_decision(&finished).map_err(|error| failed(error.to_string()))?;
    result.path = moved.path;
    Ok(result)
}

// ---------------------------------------------------------------------------
// Per-user base directories, personal descriptors and account preferences
// (HDB-68 / DIST-CTX2).
//
// Two people can share one committed `.board` identity while each keeps a
// private descriptor, instance aliases and preferences under their own
// XDG base directories: nothing personal (absolute checkout paths,
// account tokens, secrets) is ever written into the project tree.
// ---------------------------------------------------------------------------

/// Application directory name below the XDG config/data/state homes.
pub const APP_DIR_NAME: &str = "hodei/boards";

/// Application directory name below the XDG cache and runtime homes
/// (kept identical to the historical task-cache location).
pub const APP_CACHE_DIR_NAME: &str = "hodei-boards";

/// Failures resolving per-user directories or reading personal files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DirsError {
    /// No usable home directory could be determined.
    HomeUnavailable,
    /// A scope segment cannot be used as a single path component.
    InvalidSegment {
        /// Which segment failed (instance, tenant or project).
        kind: String,
        /// Offending segment value.
        value: String,
    },
    /// A personal file exists but is invalid; the path names its origin.
    InvalidPersonalFile {
        /// File that was rejected.
        path: String,
        /// Why it was rejected.
        message: String,
    },
    /// Refusing an operation that would cross directory roles
    /// (for example clearing a cache that overlaps config or state).
    OverlappingRoles {
        /// Directory that was refused.
        path: String,
        /// Role it overlaps.
        role: String,
    },
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system error message.
        message: String,
    },
}

impl std::fmt::Display for DirsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::HomeUnavailable => write!(
                formatter,
                "No directory is available for this role (no absolute XDG value and no usable home directory)"
            ),
            Self::InvalidSegment { kind, value } => write!(
                formatter,
                "Invalid {kind} segment {value:?}: expected a single token of letters, digits, '.', '_' or '-' starting with a letter or digit"
            ),
            Self::InvalidPersonalFile { path, message } => {
                write!(formatter, "Invalid personal file {path}: {message}")
            }
            Self::OverlappingRoles { path, role } => write!(
                formatter,
                "Refusing to operate on {path} because it overlaps the {role} directory"
            ),
            Self::Io { path, message } => write!(formatter, "Cannot access {path}: {message}"),
        }
    }
}

impl std::error::Error for DirsError {}

fn dirs_io(path: &Path, error: std::io::Error) -> DirsError {
    DirsError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// Whether a scope value can be one safe path component below the
/// personal instances directory. Slashes, whitespace, control marks
/// and dot-only names are rejected, so a declared scope can never
/// traverse out of the instances tree.
#[must_use]
pub fn valid_account_segment(value: &str) -> bool {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => return false,
    }
    value != "."
        && value != ".."
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
}

/// Resolved per-user base directories for this application.
///
/// Each role resolves independently: an absolute XDG value
/// (`XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`,
/// `XDG_CACHE_HOME`, `XDG_RUNTIME_DIR`) wins for its role (relative
/// values are ignored, as the specification requires), and a usable
/// `HOME` supplies the conventional defaults (`~/.config`,
/// `~/.local/share`, `~/.local/state`, `~/.cache`). A role with
/// neither stays unset (`None`) instead of failing the whole
/// resolution, so an absolute XDG config home keeps working without
/// `HOME`. On macOS the Library folders are the HOME-based defaults;
/// on Windows only the runtime role falls back to `TEMP` when
/// `XDG_RUNTIME_DIR` is absent (no `APPDATA`/`LOCALAPPDATA` values
/// are read), and the other roles use the HOME-based defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardsDirs {
    /// Configuration home (`XDG_CONFIG_HOME` or equivalent), when resolvable.
    pub config_home: Option<PathBuf>,
    /// Data home (`XDG_DATA_HOME` or equivalent), when resolvable.
    pub data_home: Option<PathBuf>,
    /// State home (`XDG_STATE_HOME` or equivalent), when resolvable.
    pub state_home: Option<PathBuf>,
    /// Cache home (`XDG_CACHE_HOME` or equivalent), when resolvable.
    pub cache_home: Option<PathBuf>,
    /// Runtime directory (`XDG_RUNTIME_DIR`), when the platform and
    /// environment provide one; never invented.
    pub runtime_dir: Option<PathBuf>,
}

impl BoardsDirs {
    /// Application configuration directory (`<config>/hodei/boards`).
    #[must_use]
    pub fn config_app_dir(&self) -> Option<PathBuf> {
        self.config_home
            .as_ref()
            .map(|home| home.join(APP_DIR_NAME))
    }

    /// Application data directory (`<data>/hodei/boards`).
    #[must_use]
    pub fn data_app_dir(&self) -> Option<PathBuf> {
        self.data_home.as_ref().map(|home| home.join(APP_DIR_NAME))
    }

    /// Application state directory (`<state>/hodei/boards`).
    #[must_use]
    pub fn state_app_dir(&self) -> Option<PathBuf> {
        self.state_home.as_ref().map(|home| home.join(APP_DIR_NAME))
    }

    /// Application cache directory (`<cache>/hodei-boards`), the one
    /// location cache clearing may empty.
    #[must_use]
    pub fn cache_app_dir(&self) -> Option<PathBuf> {
        self.cache_home
            .as_ref()
            .map(|home| home.join(APP_CACHE_DIR_NAME))
    }

    /// Application runtime directory, when a runtime home exists.
    #[must_use]
    pub fn runtime_app_dir(&self) -> Option<PathBuf> {
        self.runtime_dir
            .as_ref()
            .map(|dir| dir.join(APP_CACHE_DIR_NAME))
    }

    /// Directory holding every personal instance descriptor.
    #[must_use]
    pub fn instances_dir(&self) -> Option<PathBuf> {
        self.config_app_dir().map(|dir| dir.join("instances"))
    }

    /// File holding local instance aliases (`instances.toml`).
    #[must_use]
    pub fn instance_aliases_file(&self) -> Option<PathBuf> {
        self.config_app_dir().map(|dir| dir.join("instances.toml"))
    }

    fn require_instances_dir(&self) -> Result<PathBuf, DirsError> {
        self.instances_dir().ok_or(DirsError::HomeUnavailable)
    }

    /// Personal descriptor path for one committed scope:
    /// `instances/<instance>/tenants/<tenant>/<project>.board`.
    pub fn personal_descriptor_path(
        &self,
        instance: &str,
        tenant: &str,
        project: &str,
    ) -> Result<PathBuf, DirsError> {
        for (kind, value) in [
            ("instance", instance),
            ("tenant", tenant),
            ("project", project),
        ] {
            if !valid_account_segment(value) {
                return Err(DirsError::InvalidSegment {
                    kind: kind.to_string(),
                    value: value.to_string(),
                });
            }
        }
        Ok(self
            .require_instances_dir()?
            .join(instance)
            .join("tenants")
            .join(tenant)
            .join(format!("{project}.board")))
    }

    /// Root of one managed local project (HDB-70 / DIST-LOC1):
    /// `<data>/hodei/boards/projects/<slug>`.
    ///
    /// The data home is the durable role - unlike the cache, a
    /// managed project's Markdown and journal must survive cache
    /// clearing - and the slug is a single validated segment, so the
    /// path can never traverse out of the projects tree. The store
    /// crate owns the layout below this root; this method only
    /// applies the per-user directory policy.
    pub fn managed_project_path(&self, slug: &str) -> Result<PathBuf, DirsError> {
        if !valid_account_segment(slug) {
            return Err(DirsError::InvalidSegment {
                kind: "project".to_string(),
                value: slug.to_string(),
            });
        }
        let data_dir = self.data_app_dir().ok_or(DirsError::HomeUnavailable)?;
        Ok(data_dir.join("projects").join(slug))
    }

    /// Personal preferences path for one account: the descriptor
    /// tenant folder holds `preferences.toml` beside the descriptors.
    pub fn personal_preferences_path(
        &self,
        instance: &str,
        tenant: &str,
    ) -> Result<PathBuf, DirsError> {
        for (kind, value) in [("instance", instance), ("tenant", tenant)] {
            if !valid_account_segment(value) {
                return Err(DirsError::InvalidSegment {
                    kind: kind.to_string(),
                    value: value.to_string(),
                });
            }
        }
        Ok(self
            .require_instances_dir()?
            .join(instance)
            .join("tenants")
            .join(tenant)
            .join("preferences.toml"))
    }

    /// Local repository registry path for one account: the descriptor
    /// tenant folder holds `repositories.toml` beside descriptors and
    /// preferences (HDB-71). The file records locally attached
    /// repository bindings keyed by their stable instance, tenant,
    /// project and source identity; it declares no credentials and
    /// never replaces the committed `.board` link.
    pub fn repositories_path(&self, instance: &str, tenant: &str) -> Result<PathBuf, DirsError> {
        for (kind, value) in [("instance", instance), ("tenant", tenant)] {
            if !valid_account_segment(value) {
                return Err(DirsError::InvalidSegment {
                    kind: kind.to_string(),
                    value: value.to_string(),
                });
            }
        }
        Ok(self
            .require_instances_dir()?
            .join(instance)
            .join("tenants")
            .join(tenant)
            .join("repositories.toml"))
    }
}

fn absolute_env_path(
    get: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    name: &str,
) -> Option<PathBuf> {
    let raw = get(name)?;
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    // The XDG specification only honors absolute values; a relative
    // one is ignored so it can never silently relocate user data.
    path.is_absolute().then_some(path)
}

#[cfg(all(unix, not(target_os = "macos")))]
fn home_based_defaults(home: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    (
        home.join(".config"),
        home.join(".local/share"),
        home.join(".local/state"),
        home.join(".cache"),
    )
}

#[cfg(target_os = "macos")]
fn home_based_defaults(home: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let support = home.join("Library/Application Support");
    (
        support.clone(),
        support,
        home.join("Library/Logs"),
        home.join("Library/Caches"),
    )
}

#[cfg(not(any(unix, target_os = "macos")))]
fn home_based_defaults(home: &Path) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    (
        home.join(".config"),
        home.join(".local/share"),
        home.join(".local/state"),
        home.join(".cache"),
    )
}

/// Resolves the base directories from an injected environment lookup,
/// so tests and callers can supply a hermetic environment.
pub fn resolve_boards_dirs_with(
    get: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<BoardsDirs, DirsError> {
    // HOME only supplies defaults: a role whose absolute XDG value
    // is present resolves without it, and a role with neither stays
    // unset instead of failing every other role (HDB-68 minor c).
    let home = get("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let defaults = home.as_deref().map(home_based_defaults);
    let runtime_dir = absolute_env_path(&get, "XDG_RUNTIME_DIR").or_else(|| {
        #[cfg(windows)]
        {
            absolute_env_path(&get, "TEMP")
        }
        #[cfg(not(windows))]
        {
            None
        }
    });
    let pick = |xdg: Option<PathBuf>, fallback: Option<PathBuf>| xdg.or(fallback);
    Ok(BoardsDirs {
        config_home: pick(
            absolute_env_path(&get, "XDG_CONFIG_HOME"),
            defaults.as_ref().map(|d| d.0.clone()),
        ),
        data_home: pick(
            absolute_env_path(&get, "XDG_DATA_HOME"),
            defaults.as_ref().map(|d| d.1.clone()),
        ),
        state_home: pick(
            absolute_env_path(&get, "XDG_STATE_HOME"),
            defaults.as_ref().map(|d| d.2.clone()),
        ),
        cache_home: pick(
            absolute_env_path(&get, "XDG_CACHE_HOME"),
            defaults.as_ref().map(|d| d.3.clone()),
        ),
        runtime_dir,
    })
}

/// Resolves the base directories from the process environment.
pub fn app_dirs() -> Result<BoardsDirs, DirsError> {
    resolve_boards_dirs_with(|name| std::env::var_os(name))
}

/// Local names for canonical instance identifiers.
///
/// The registry file (`instances.toml` below the config app
/// directory) maps short local aliases to the canonical instance a
/// committed `.board` declares, for example `prod = "hodei.example"`.
/// Aliases are per-user: they never appear in the project tree, and
/// two users may name the same canonical instance differently.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstanceAliases {
    /// Alias to canonical instance, in alias order.
    map: BTreeMap<String, String>,
}

impl InstanceAliases {
    /// Canonical instance for a name: the alias target when the name
    /// is a registered alias, otherwise the name itself. Chains are
    /// followed with a bounded walk so a cyclic registry resolves to
    /// the last name before the cycle instead of looping.
    #[must_use]
    pub fn canonical_instance(&self, name: &str) -> String {
        let mut current = name.to_string();
        for _ in 0..8 {
            match self.map.get(current.as_str()) {
                Some(next) if next != &current => current = next.clone(),
                _ => break,
            }
        }
        current
    }

    /// Registered aliases pointing at one canonical instance, sorted.
    #[must_use]
    pub fn aliases_for(&self, canonical: &str) -> Vec<String> {
        self.map
            .iter()
            .filter(|(_, target)| self.canonical_instance(target) == canonical)
            .map(|(alias, _)| alias.clone())
            .collect()
    }

    /// All registered alias to canonical pairs, in alias order.
    #[must_use]
    pub fn entries(&self) -> Vec<(String, String)> {
        self.map
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }
}

/// Parses the `instances.toml` alias registry subset.
fn parse_instance_aliases(content: &str, path: &Path) -> Result<InstanceAliases, DirsError> {
    let invalid = |message: String| DirsError::InvalidPersonalFile {
        path: path.display().to_string(),
        message,
    };
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    let mut in_aliases = true;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_aliases = line[1..line.len() - 1].trim() == "aliases";
            continue;
        }
        if !in_aliases {
            continue;
        }
        let separator = [line.find('='), line.find(':')]
            .into_iter()
            .flatten()
            .min()
            .ok_or_else(|| {
                invalid(format!(
                    "expected an `alias = \"instance\"` line, found {line:?}"
                ))
            })?;
        let alias = line[..separator]
            .trim()
            .trim_matches(|ch| ch == '"' || ch == '\'');
        let canonical = line[separator + 1..]
            .trim()
            .trim_matches(|ch| ch == '"' || ch == '\'');
        if !valid_account_segment(alias) || !valid_account_segment(canonical) {
            return Err(invalid(format!(
                "invalid alias entry {line:?}: names must be single tokens"
            )));
        }
        if map
            .insert(alias.to_string(), canonical.to_string())
            .is_some()
        {
            return Err(invalid(format!("duplicate alias {alias:?}")));
        }
    }
    Ok(InstanceAliases { map })
}

/// Loads the local instance alias registry; a missing file means no
/// aliases. An invalid registry is a typed error naming its origin;
/// resolution can then continue with canonical names only.
pub fn load_instance_aliases(dirs: &BoardsDirs) -> Result<InstanceAliases, DirsError> {
    let Some(path) = dirs.instance_aliases_file() else {
        return Ok(InstanceAliases::default());
    };
    if !path.is_file() {
        return Ok(InstanceAliases::default());
    }
    let content = fs::read_to_string(&path).map_err(|error| dirs_io(&path, error))?;
    parse_instance_aliases(&content, &path)
}

/// Per-account preferences, isolated by (instance, tenant).
///
/// Preferences are advisory only: they can shape local presentation
/// (for example the preferred editor) but never grant scope,
/// permissions or repository binding, which stay governed by the
/// committed `.board` link and the repository match. An invalid
/// preferences file is a typed error naming its origin and does not
/// alter any project link.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PersonalPreferences {
    /// Preferred editor command for this account, when set.
    pub editor: Option<String>,
}

/// Loads the preferences of one account; a missing file means no
/// preferences. Unknown versions and malformed lines are rejected
/// with the file path as origin.
pub fn load_personal_preferences(
    dirs: &BoardsDirs,
    instance: &str,
    tenant: &str,
) -> Result<Option<PersonalPreferences>, DirsError> {
    let path = dirs.personal_preferences_path(instance, tenant)?;
    if !path.is_file() {
        return Ok(None);
    }
    let content = fs::read_to_string(&path).map_err(|error| dirs_io(&path, error))?;
    let invalid = |message: String| DirsError::InvalidPersonalFile {
        path: path.display().to_string(),
        message,
    };
    let mut preferences = PersonalPreferences::default();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let separator = [line.find('='), line.find(':')]
            .into_iter()
            .flatten()
            .min()
            .ok_or_else(|| invalid(format!("expected a `key = value` line, found {line:?}")))?;
        let key = line[..separator].trim();
        let value = line[separator + 1..]
            .trim()
            .trim_matches(|ch| ch == '"' || ch == '\'')
            .to_string();
        match key {
            "version" => {
                if value != "1" {
                    return Err(invalid(format!(
                        "unsupported preferences version {value:?}: expected 1"
                    )));
                }
            }
            "editor" => preferences.editor = Some(value),
            // Unknown keys are ignored so newer files stay readable;
            // they carry no authority (see PersonalPreferences).
            _ => {}
        }
    }
    Ok(Some(preferences))
}

/// Saves the preferences of one account, creating parent folders and
/// publishing through a same-directory rename.
pub fn save_personal_preferences(
    dirs: &BoardsDirs,
    instance: &str,
    tenant: &str,
    preferences: &PersonalPreferences,
) -> Result<PathBuf, DirsError> {
    let path = dirs.personal_preferences_path(instance, tenant)?;
    let mut content = String::from("version = 1\n");
    if let Some(editor) = &preferences.editor {
        content.push_str(&format!(
            "editor = \"{}\"\n",
            editor.replace('\\', "\\\\").replace('"', "\\\"")
        ));
    }
    write_atomic(&path, &content).map_err(|message| DirsError::Io {
        path: path.display().to_string(),
        message,
    })?;
    Ok(path)
}

/// Outcome of emptying the application cache directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheClearReport {
    /// Directory that was emptied (now absent; recreated on demand).
    pub directory: PathBuf,
    /// Files removed.
    pub removed_files: u64,
    /// Bytes removed across those files.
    pub removed_bytes: u64,
}

fn count_cache_tree(path: &Path) -> Result<(u64, u64), DirsError> {
    // Never follow symlinks (HDB-68 minor b): a link is counted as
    // one entry of its own length, so a cycle cannot fail the whole
    // clear and a linked outside tree is never counted or removed
    // through the cache (`remove_dir_all` removes links themselves).
    let metadata = fs::symlink_metadata(path).map_err(|error| dirs_io(path, error))?;
    if metadata.file_type().is_symlink() {
        return Ok((1, metadata.len()));
    }
    if metadata.is_dir() {
        let mut files = 0u64;
        let mut bytes = 0u64;
        let entries = fs::read_dir(path).map_err(|error| dirs_io(path, error))?;
        for entry in entries {
            let entry = entry.map_err(|error| dirs_io(path, error))?;
            let (child_files, child_bytes) = count_cache_tree(&entry.path())?;
            files += child_files;
            bytes += child_bytes;
        }
        Ok((files, bytes))
    } else {
        Ok((1, metadata.len()))
    }
}

/// Empties the application cache directory and nothing else.
///
/// Drafts live in the project tree, pending proposal and promotion
/// records live in project or workspace record stores, and personal
/// descriptors and preferences live in the config home: none of them
/// is touched, because clearing only ever removes the cache app
/// directory. The operation refuses - with a typed error - when the
/// resolved cache directory overlaps the config, data, state or
/// runtime app directories, so a hostile or mistaken
/// `XDG_CACHE_HOME` can never turn a cache wipe into a config wipe.
pub fn clear_cache(dirs: &BoardsDirs) -> Result<CacheClearReport, DirsError> {
    let Some(cache_app) = dirs.cache_app_dir() else {
        return Err(DirsError::HomeUnavailable);
    };
    let target = absolute_lexical(&cache_app);
    let mut roles: Vec<(PathBuf, &str)> = Vec::new();
    if let Some(config) = dirs.config_app_dir() {
        roles.push((absolute_lexical(&config), "config"));
    }
    if let Some(data) = dirs.data_app_dir() {
        roles.push((absolute_lexical(&data), "data"));
    }
    if let Some(state) = dirs.state_app_dir() {
        roles.push((absolute_lexical(&state), "state"));
    }
    if let Some(cache_home) = &dirs.cache_home {
        roles.push((absolute_lexical(cache_home), "cache home"));
    }
    if let Some(runtime) = dirs.runtime_app_dir() {
        roles.push((absolute_lexical(&runtime), "runtime"));
    }
    if target.parent().is_none() {
        return Err(DirsError::OverlappingRoles {
            path: target.display().to_string(),
            role: "filesystem root".to_string(),
        });
    }
    for (role_path, role) in &roles {
        if target.starts_with(role_path) || role_path.starts_with(&target) {
            // The cache home itself legitimately contains the cache
            // app directory; only equality or containment in the
            // other direction is an overlap.
            if *role == "cache home" && target.starts_with(role_path) {
                continue;
            }
            return Err(DirsError::OverlappingRoles {
                path: target.display().to_string(),
                role: role.to_string(),
            });
        }
    }
    if !target.exists() {
        return Ok(CacheClearReport {
            directory: target,
            removed_files: 0,
            removed_bytes: 0,
        });
    }
    let (removed_files, removed_bytes) = count_cache_tree(&target)?;
    fs::remove_dir_all(&target).map_err(|error| dirs_io(&target, error))?;
    Ok(CacheClearReport {
        directory: target,
        removed_files,
        removed_bytes,
    })
}

/// Failure to obtain a credential from the system secret store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CredentialError {
    /// No system secret store is reachable (no Secret Service on
    /// Linux, no `secret-tool`, no keychain on other platforms).
    Unavailable(String),
    /// The store answered but holds no credential for the account.
    NotFound {
        /// Service name that was looked up.
        service: String,
        /// Account name that was looked up.
        account: String,
    },
    /// The lookup itself was invalid (empty or control-bearing names).
    Invalid(String),
}

impl std::fmt::Display for CredentialError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(detail) => {
                write!(formatter, "System credential store unavailable: {detail}")
            }
            Self::NotFound { service, account } => write!(
                formatter,
                "No credential in the system secret store for service {service} account {account}"
            ),
            Self::Invalid(detail) => write!(formatter, "Invalid credential lookup: {detail}"),
        }
    }
}

impl std::error::Error for CredentialError {}

/// Source of credentials: always the operating system's secret
/// store, never a project file. Descriptors (`.board`, personal
/// descriptors) declare scope only; the matching credential is
/// fetched by (service, account) when a caller needs it.
pub trait CredentialStore {
    /// Returns the credential for (service, account), or `None` when
    /// the store holds none. Absence is never filled from disk.
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, CredentialError>;
}

/// Account name under which a scope's credential is stored:
/// `<instance>/<tenant>/<project>`.
#[must_use]
pub fn credential_account(instance: &str, tenant: &str, project: &str) -> String {
    format!("{instance}/{tenant}/{project}")
}

/// Service name for Boards credentials in the system secret store.
pub const CREDENTIAL_SERVICE: &str = "hodei-boards";

/// Maps one `secret-tool lookup` outcome to a credential answer.
/// Exit 0 yields the secret (a trailing newline is framing, not
/// content); exit 1 with a service-activation failure means the
/// Secret Service itself is unreachable, which is `Unavailable`,
/// not `NotFound`.
fn map_secret_tool_output(
    success: bool,
    stdout: &str,
    stderr: &str,
) -> Result<Option<String>, CredentialError> {
    if success {
        let secret = stdout.trim_end_matches(['\n', '\r']);
        return Ok((!secret.is_empty()).then(|| secret.to_string()));
    }
    let detail = stderr.trim();
    if detail.contains("not activatable")
        || detail.contains("Cannot autolaunch")
        || detail.contains("Failed to connect")
    {
        return Err(CredentialError::Unavailable(detail.to_string()));
    }
    Ok(None)
}

fn lookup_with_program(
    program: &str,
    service: &str,
    account: &str,
) -> Result<Option<String>, CredentialError> {
    if service.is_empty()
        || account.is_empty()
        || service.chars().any(|ch| ch.is_control())
        || account.chars().any(|ch| ch.is_control())
    {
        return Err(CredentialError::Invalid(
            "service and account must be non-empty without control characters".to_string(),
        ));
    }
    let output = Command::new(program)
        .args(["lookup", "service", service, "account", account])
        .output()
        .map_err(|error| CredentialError::Unavailable(format!("cannot run {program}: {error}")))?;
    map_secret_tool_output(
        output.status.success(),
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    )
}

/// Credential store backed by the operating system's Secret Service
/// via `secret-tool` on Unix. On platforms without Secret Service
/// support it reports `Unavailable` instead of ever reading a
/// credential from a file.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemCredentialStore;

impl CredentialStore for SystemCredentialStore {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, CredentialError> {
        #[cfg(unix)]
        {
            lookup_with_program("secret-tool", service, account)
        }
        #[cfg(not(unix))]
        {
            let _ = (service, account);
            Err(CredentialError::Unavailable(
                "no Secret Service backend is wired for this platform".to_string(),
            ))
        }
    }
}

// --- Task worktrees across repositories (HDB-86 / DIST-WT1) ---
//
// `start` binds one task, one declared session and the affected
// repositories before any tree is created: the existing native claim
// (source + task scope, HDB-72/AG1) reserves the task and a durable
// manifest links it to one linked worktree per repository. The
// manifest is anchored at the clone-common Git directory of every
// affected repository (the same shared anchor the claims use), so it
// is discoverable from the primary checkout, from any prepared
// worktree, and after a partial failure. Checkout identity is never
// reinvented: verification reuses `CheckoutIdentity` (HDB-69).
//
// Failure and cleanup semantics are conservative by construction:
// a failed tree keeps the manifest and the reservation so the same
// start can resume without duplicating the trees that succeeded;
// cleanup previews before acting and only ever removes trees that
// are registered, identity-matching and clean, through
// `git worktree remove` without `--force`. Dirty, moved, foreign or
// other-session trees are preserved, foreign files are never
// deleted, and a lease timeout never confirms that a session
// stopped: nothing is released on expiry alone.

/// One repository taking part in a task-worktree start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeRepoRequest {
    /// Existing Git checkout (any directory inside it).
    pub source: PathBuf,
    /// Branch for this repository's tree; overrides the start branch.
    pub branch: Option<String>,
}

/// Request to prepare (or resume) the worktrees of one task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeStartRequest {
    /// Task identifier as shown to the user (prefix-insensitive).
    pub task_id: String,
    /// Declared session identifier binding this preparation.
    pub session_id: String,
    /// Declared local actor holding the task reservation.
    pub actor: String,
    /// Affected repositories, in preparation order.
    pub repos: Vec<TaskWorktreeRepoRequest>,
    /// Parent directory for the new trees; defaults beside the
    /// primary checkout.
    pub worktrees_dir: Option<PathBuf>,
    /// Branch used for every repository without its own override.
    pub branch: Option<String>,
    /// Claim lease time-to-live in seconds.
    pub ttl_secs: i64,
    /// Current time as Unix seconds (injected for determinism).
    pub now_unix: i64,
}

/// Lifecycle status of one manifest entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskWorktreeEntryStatus {
    /// Reserved in the manifest; the tree is not created yet.
    Pending,
    /// The tree exists and its identity was verified.
    Ready,
    /// Creation or verification failed; the reservation stands.
    Failed,
    /// The tree was removed by a confirmed cleanup.
    Removed,
}

impl TaskWorktreeEntryStatus {
    /// Stable report label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Failed => "failed",
            Self::Removed => "removed",
        }
    }
}

/// One repository bound to a task session by the manifest.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskWorktreeManifestEntry {
    /// Source checkout top level when the entry was reserved.
    pub source: PathBuf,
    /// Clone-common Git directory of the source (physical identity).
    pub source_common_dir: PathBuf,
    /// Prepared linked-worktree path.
    pub worktree: PathBuf,
    /// Branch the worktree must be attached to.
    pub branch: String,
    /// Entry lifecycle status.
    pub status: TaskWorktreeEntryStatus,
    /// Last creation/verification failure, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Durable binding of one task + session to its repository trees.
///
/// A copy lives under the common Git directory of the primary and of
/// every affected repository, so the binding is found from any of
/// them. Copies are rewritten together on every transition.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskWorktreeManifest {
    /// Manifest schema version (currently 1).
    pub version: u32,
    /// Canonical task identifier (claim scope).
    pub task_id: String,
    /// Declared session identifier.
    pub session_id: String,
    /// Declared local actor holding the reservation.
    pub actor: String,
    /// Claim scope (source + task through the shared store).
    pub claim_scope: String,
    /// Reservation generation confirmed at start/resume.
    pub claim_generation: u64,
    /// Primary project root that owns the task reservation.
    pub primary_root: PathBuf,
    /// Clone-common Git directory of the primary repository.
    pub primary_common_dir: PathBuf,
    /// One entry per affected repository, in request order.
    pub entries: Vec<TaskWorktreeManifestEntry>,
}

/// Failure of a task-worktree start, inspect or cleanup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskWorktreeError {
    /// Caller input is invalid.
    Invalid(String),
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system (or storage) message.
        message: String,
    },
    /// The underlying project could not be opened or read.
    Project(String),
    /// The native claim store refused or failed the reservation.
    Claim(crate::claims::ClaimStoreError),
    /// The task does not exist in the primary project.
    TaskNotFound(String),
    /// No manifest binds this task/session.
    ManifestNotFound {
        /// Task identifier requested.
        task_id: String,
        /// Session identifier requested, when given.
        session_id: Option<String>,
    },
    /// Several sessions bind this task; one must be named.
    AmbiguousSessions {
        /// Task identifier requested.
        task_id: String,
        /// Session identifiers that bind it.
        sessions: Vec<String>,
    },
    /// The named session/actor does not own the existing binding;
    /// nothing was changed.
    SessionMismatch(String),
    /// A manifest file exists but cannot be parsed.
    CorruptManifest {
        /// Manifest path involved.
        path: String,
        /// Parse failure message.
        message: String,
    },
    /// Preparation stopped partway: trees before the failure stay
    /// ready and reserved, the manifest records where it stopped,
    /// and re-running the same start resumes without duplicating.
    PartialFailure(TaskWorktreeStartReport),
}

impl std::fmt::Display for TaskWorktreeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => write!(f, "invalid task worktree input: {message}"),
            Self::Io { path, message } => write!(f, "cannot access {path}: {message}"),
            Self::Project(message) => write!(f, "{message}"),
            Self::Claim(error) => write!(f, "{error}"),
            Self::TaskNotFound(task_id) => write!(f, "task {task_id} was not found in this project"),
            Self::ManifestNotFound {
                task_id,
                session_id,
            } => match session_id {
                Some(session) => write!(
                    f,
                    "no task worktree reservation binds task {task_id} to session {session}"
                ),
                None => write!(f, "no task worktree reservation binds task {task_id}"),
            },
            Self::AmbiguousSessions { task_id, sessions } => write!(
                f,
                "task {task_id} is bound to several sessions ({}); name one with --session",
                sessions.join(", ")
            ),
            Self::SessionMismatch(message) => write!(f, "{message}"),
            Self::CorruptManifest { path, message } => {
                write!(f, "task worktree manifest at {path} is unreadable: {message}")
            }
            Self::PartialFailure(report) => write!(
                f,
                "task worktree preparation for {} stopped partway; reservation generation {} stands \
                 and the same start can be resumed",
                report.task_id, report.claim_generation
            ),
        }
    }
}

impl std::error::Error for TaskWorktreeError {}

impl From<crate::claims::ClaimStoreError> for TaskWorktreeError {
    fn from(error: crate::claims::ClaimStoreError) -> Self {
        Self::Claim(error)
    }
}

fn task_worktree_io(path: &Path, error: impl std::fmt::Display) -> TaskWorktreeError {
    TaskWorktreeError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// Slug used for branch and directory names derived from an id.
fn task_worktree_slug(value: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true;
    for ch in value.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

fn validate_task_worktree_session(session_id: &str) -> Result<(), TaskWorktreeError> {
    let invalid = || {
        TaskWorktreeError::Invalid(format!(
            "session id {session_id:?} must be a non-empty identifier without path separators or control characters"
        ))
    };
    if session_id.is_empty()
        || session_id.len() > 128
        || session_id == "."
        || session_id == ".."
        || session_id.contains('/')
        || session_id.contains('\\')
        || session_id.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    Ok(())
}

fn canonical_or_lexical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| absolute_lexical(path))
}

fn same_path(left: &Path, right: &Path) -> bool {
    canonical_or_lexical(left) == canonical_or_lexical(right)
}

/// Runs Git read/write helper returning trimmed stdout on success.
fn task_worktree_git_ok(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Runs Git returning stdout, or a typed message with Git's stderr.
fn task_worktree_git_run(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if output.status.success() {
        Ok(stdout)
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        Err(if stderr.is_empty() {
            format!("git {} failed", args.join(" "))
        } else {
            stderr
        })
    }
}

/// One registered linked worktree as reported by Git.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RegisteredWorktree {
    path: PathBuf,
    branch: Option<String>,
    detached: bool,
    locked: Option<String>,
    prunable: Option<String>,
}

fn registered_worktrees(source: &Path) -> Vec<RegisteredWorktree> {
    let Some(text) = task_worktree_git_ok(source, &["worktree", "list", "--porcelain"]) else {
        return Vec::new();
    };
    let mut trees = Vec::new();
    let mut current: Option<RegisteredWorktree> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("worktree ") {
            if let Some(done) = current.take() {
                trees.push(done);
            }
            current = Some(RegisteredWorktree {
                path: PathBuf::from(rest.trim()),
                branch: None,
                detached: false,
                locked: None,
                prunable: None,
            });
        } else if let Some(tree) = &mut current {
            if let Some(rest) = line.strip_prefix("branch refs/heads/") {
                tree.branch = Some(rest.trim().to_string());
            } else if line == "detached" {
                tree.detached = true;
            } else if let Some(rest) = line.strip_prefix("locked") {
                tree.locked = Some(
                    rest.trim()
                        .trim_start_matches(char::is_whitespace)
                        .to_string(),
                );
            } else if let Some(rest) = line.strip_prefix("prunable") {
                tree.prunable = Some(rest.trim().to_string());
            }
        }
    }
    if let Some(done) = current {
        trees.push(done);
    }
    trees
}

/// Directory holding the task-worktree manifests of one clone.
#[must_use]
pub fn task_worktree_manifest_dir(common_dir: &Path) -> PathBuf {
    common_dir.join("backlog.md").join("task-worktrees")
}

/// Deterministic manifest path for one task + session in a clone.
#[must_use]
pub fn task_worktree_manifest_path(common_dir: &Path, task_id: &str, session_id: &str) -> PathBuf {
    let key = crate::locks::sha256_hex(format!("{task_id}\u{0}{session_id}").as_bytes());
    task_worktree_manifest_dir(common_dir).join(format!("{key}.json"))
}

/// Loads one task-worktree manifest from disk.
pub fn load_task_worktree_manifest(path: &Path) -> Result<TaskWorktreeManifest, TaskWorktreeError> {
    let content = fs::read_to_string(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            TaskWorktreeError::ManifestNotFound {
                task_id: String::new(),
                session_id: None,
            }
        } else {
            task_worktree_io(path, error)
        }
    })?;
    serde_json::from_str(&content).map_err(|error| TaskWorktreeError::CorruptManifest {
        path: path.display().to_string(),
        message: error.to_string(),
    })
}

/// Lists the manifests binding one task in a clone-common directory.
pub fn list_task_worktree_manifests(
    common_dir: &Path,
    task_id: &str,
) -> Result<Vec<TaskWorktreeManifest>, TaskWorktreeError> {
    let dir = task_worktree_manifest_dir(common_dir);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(task_worktree_io(&dir, error)),
    };
    let mut manifests = Vec::new();
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    for path in paths {
        let manifest = load_task_worktree_manifest(&path)?;
        if task_worktree_ids_match(task_id, &manifest.task_id) {
            manifests.push(manifest);
        }
    }
    Ok(manifests)
}

fn persist_task_worktree_manifest(
    manifest: &TaskWorktreeManifest,
) -> Result<(), TaskWorktreeError> {
    let content = serde_json::to_string_pretty(manifest)
        .map_err(|error| task_worktree_io(Path::new("task-worktrees"), error))?;
    let mut commons: Vec<PathBuf> = vec![manifest.primary_common_dir.clone()];
    for entry in &manifest.entries {
        if !commons.contains(&entry.source_common_dir) {
            commons.push(entry.source_common_dir.clone());
        }
    }
    for common in &commons {
        let path = task_worktree_manifest_path(common, &manifest.task_id, &manifest.session_id);
        write_atomic(&path, &content).map_err(|message| task_worktree_io(&path, message))?;
    }
    Ok(())
}

fn remove_task_worktree_manifest_files(manifest: &TaskWorktreeManifest) {
    let mut commons: Vec<PathBuf> = vec![manifest.primary_common_dir.clone()];
    for entry in &manifest.entries {
        if !commons.contains(&entry.source_common_dir) {
            commons.push(entry.source_common_dir.clone());
        }
    }
    for common in &commons {
        let path = task_worktree_manifest_path(common, &manifest.task_id, &manifest.session_id);
        let _ = fs::remove_file(path);
    }
}

/// Primary clone-common directory of a project, when it has a Git
/// checkout identity to anchor shared task-worktree state.
fn primary_common_dir(
    project: &crate::project::ProjectContext,
) -> Result<PathBuf, TaskWorktreeError> {
    project
        .checkout
        .as_ref()
        .and_then(|checkout| checkout.common_dir.clone())
        .ok_or_else(|| {
            TaskWorktreeError::Invalid(
                "task worktrees require a Git checkout with a common directory; \
                 open the project from a Git worktree"
                    .to_string(),
            )
        })
}

/// Outcome of one prepared (or resumed) repository tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeStartEntry {
    /// Source checkout top level.
    pub source: PathBuf,
    /// Clone-common Git directory of the source.
    pub source_common_dir: PathBuf,
    /// Prepared linked-worktree path.
    pub worktree: PathBuf,
    /// Branch the tree is attached to.
    pub branch: String,
    /// Final entry status for this call.
    pub status: TaskWorktreeEntryStatus,
    /// Whether an already-registered tree was reused as-is.
    pub reused: bool,
    /// Checkout identity verified inside the prepared tree.
    pub identity_ok: bool,
    /// Failure detail, when this entry stopped the start.
    pub error: Option<String>,
}

/// Report of a task-worktree start, complete or partial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeStartReport {
    /// Canonical task identifier.
    pub task_id: String,
    /// Declared session identifier.
    pub session_id: String,
    /// Declared local actor.
    pub actor: String,
    /// Claim scope reserved in the primary project.
    pub claim_scope: String,
    /// Reservation generation confirmed by this call.
    pub claim_generation: u64,
    /// Whether a previous manifest for this task + session existed.
    pub resumed: bool,
    /// Per-repository outcomes in request order.
    pub entries: Vec<TaskWorktreeStartEntry>,
}

fn local_task_worktree_principal(
    actor: &str,
) -> Result<hodei_boards_core::VerifiedPrincipal, TaskWorktreeError> {
    hodei_boards_core::VerifiedPrincipal::new(
        actor.trim(),
        hodei_boards_core::PRINCIPAL_LOCAL,
        None,
        hodei_boards_core::PROVIDER_COMPATIBLE_FILE,
    )
    .map_err(|error| TaskWorktreeError::Invalid(error.to_string()))
}

fn claim_task_worktree(
    project: &crate::project::ProjectContext,
    task: &crate::task::Task,
    actor: &str,
    ttl_secs: i64,
    now_unix: i64,
) -> Result<hodei_boards_core::ClaimRecord, TaskWorktreeError> {
    let store = crate::claims::FileClaimStore::for_project(project);
    let record = store.claim(hodei_boards_core::ClaimRequest {
        scope: task.id.clone(),
        provider: hodei_boards_core::PROVIDER_COMPATIBLE_FILE.to_string(),
        principal: local_task_worktree_principal(actor)?,
        lease_ttl_secs: ttl_secs,
        now_unix,
        observed_revision: crate::claims::task_revision(task),
        delegation: None,
        delegator_may: false,
    })?;
    Ok(record)
}

/// Expected destination of one repository's tree. The source
/// segment carries a short hash of the clone-common directory, so
/// two physical clones sharing a directory name never collide.
fn task_worktree_destination(
    worktrees_dir: &Path,
    task_slug: &str,
    source_toplevel: &Path,
    source_common_dir: &Path,
) -> PathBuf {
    let source_name = source_toplevel
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "repo".to_string());
    let fingerprint =
        &crate::locks::sha256_hex(source_common_dir.to_string_lossy().as_bytes())[..8];
    worktrees_dir.join(task_slug).join(format!(
        "{}-{fingerprint}",
        task_worktree_slug(&source_name)
    ))
}

/// Whether two task identifiers name the same bound task: exact,
/// slug-equal, or a numeric shorthand matching the canonical suffix.
fn task_worktree_ids_match(left: &str, right: &str) -> bool {
    if left == right || task_worktree_slug(left) == task_worktree_slug(right) {
        return true;
    }
    let numeric_suffix = |value: &str| -> Option<String> {
        let slug = task_worktree_slug(value);
        let digits: String = slug
            .rsplit('-')
            .next()
            .unwrap_or_default()
            .chars()
            .filter(|ch| ch.is_ascii_digit())
            .collect();
        if !digits.is_empty() && slug.ends_with(&digits) {
            Some(digits)
        } else {
            None
        }
    };
    let is_shorthand =
        |value: &str| !value.is_empty() && value.chars().all(|ch| ch.is_ascii_digit());
    (is_shorthand(left) && numeric_suffix(right).as_deref() == Some(left.trim_start_matches('0')))
        || (is_shorthand(right)
            && numeric_suffix(left).as_deref() == Some(right.trim_start_matches('0')))
}

/// Verifies one prepared tree against its expected identity (HDB-69).
fn verify_prepared_tree(
    entry: &TaskWorktreeManifestEntry,
) -> Result<crate::project::CheckoutIdentity, String> {
    let identity = crate::project::checkout_identity_at(&entry.worktree)
        .ok_or_else(|| "the prepared tree does not resolve through Git".to_string())?;
    if identity.common_dir.as_deref() != Some(entry.source_common_dir.as_path()) {
        return Err(
            "prepared tree belongs to a different clone (common directory differs)".to_string(),
        );
    }
    if identity.branch.as_deref() != Some(entry.branch.as_str()) {
        return Err(format!(
            "prepared tree is attached to {:?}, expected branch {:?}",
            identity.branch, entry.branch
        ));
    }
    match &identity.worktree_root {
        Some(root) if same_path(root, &entry.worktree) => {}
        other => {
            return Err(format!(
                "prepared tree resolves to a different worktree root ({})",
                other
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "-".to_string())
            ));
        }
    }
    Ok(identity)
}

/// Creates one tree, or reuses the registered one. Never deletes or
/// overwrites anything already at the destination.
fn ensure_task_worktree_tree(entry: &TaskWorktreeManifestEntry) -> Result<bool, String> {
    let registered = registered_worktrees(&entry.source);
    if let Some(found) = registered
        .iter()
        .find(|tree| same_path(&tree.path, &entry.worktree))
    {
        if found.prunable.is_some() {
            return Err(format!(
                "a prunable registration points at {}; the tree was moved or removed and is preserved untouched",
                entry.worktree.display()
            ));
        }
        verify_prepared_tree(entry)?;
        return Ok(true);
    }
    if fs::symlink_metadata(&entry.worktree).is_ok() {
        return Err(format!(
            "destination {} already exists and is not a registered worktree of {}; preserved untouched",
            entry.worktree.display(),
            entry.source.display()
        ));
    }
    if let Some(parent) = entry.worktree.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let branch_ref = format!("refs/heads/{}", entry.branch);
    let branch_exists = task_worktree_git_ok(
        &entry.source,
        &["rev-parse", "--verify", "--quiet", &branch_ref],
    )
    .is_some();
    let mut args: Vec<&str> = vec!["worktree", "add"];
    if branch_exists {
        args.push(
            entry
                .worktree
                .to_str()
                .ok_or_else(|| "worktree destination is not valid UTF-8".to_string())?,
        );
        args.push(&entry.branch);
    } else {
        args.push("-b");
        args.push(&entry.branch);
        args.push(
            entry
                .worktree
                .to_str()
                .ok_or_else(|| "worktree destination is not valid UTF-8".to_string())?,
        );
    }
    task_worktree_git_run(&entry.source, &args)?;
    verify_prepared_tree(entry)?;
    Ok(false)
}

fn start_report_from(
    manifest: &TaskWorktreeManifest,
    resumed: bool,
    reused: &[bool],
    identity_ok: &[bool],
) -> TaskWorktreeStartReport {
    TaskWorktreeStartReport {
        task_id: manifest.task_id.clone(),
        session_id: manifest.session_id.clone(),
        actor: manifest.actor.clone(),
        claim_scope: manifest.claim_scope.clone(),
        claim_generation: manifest.claim_generation,
        resumed,
        entries: manifest
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| TaskWorktreeStartEntry {
                source: entry.source.clone(),
                source_common_dir: entry.source_common_dir.clone(),
                worktree: entry.worktree.clone(),
                branch: entry.branch.clone(),
                status: entry.status,
                reused: reused.get(index).copied().unwrap_or(false),
                identity_ok: identity_ok.get(index).copied().unwrap_or(false),
                error: entry.error.clone(),
            })
            .collect(),
    }
}

/// Prepares (or resumes) one linked worktree per affected repository
/// for a task held by `actor` in `session_id`.
///
/// The native claim of the primary project (source + task scope) is
/// acquired first; a contended claim creates nothing and changes no
/// other session. The manifest is persisted before the first tree is
/// created and after every tree, so a failure on a later repository
/// leaves the earlier trees ready, the reservation standing, and
/// the same call resumable: trees already registered for this
/// session are reused, never duplicated. A destination that exists
/// without being this repository's registered worktree is refused
/// and preserved untouched.
pub fn start_task_worktrees(
    project: &crate::project::ProjectContext,
    request: &TaskWorktreeStartRequest,
) -> Result<TaskWorktreeStartReport, TaskWorktreeError> {
    validate_task_worktree_session(&request.session_id)?;
    if request.actor.trim().is_empty() {
        return Err(TaskWorktreeError::Invalid(
            "actor must be a non-empty declared local principal".to_string(),
        ));
    }
    if request.task_id.trim().is_empty() || request.task_id.chars().any(char::is_control) {
        return Err(TaskWorktreeError::Invalid(
            "task id must be non-empty and free of control characters".to_string(),
        ));
    }
    if request.ttl_secs <= 0 {
        return Err(TaskWorktreeError::Invalid(
            "claim ttl must be positive".to_string(),
        ));
    }
    if request.repos.is_empty() {
        return Err(TaskWorktreeError::Invalid(
            "at least one affected repository is required".to_string(),
        ));
    }
    let primary_common = primary_common_dir(project)?;
    let tasks = crate::task::load_all_tasks(project)
        .map_err(|error| TaskWorktreeError::Project(error.to_string()))?;
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let task = tasks
        .iter()
        .find(|candidate| crate::task::task_ids_equal(&request.task_id, &candidate.id, &prefix))
        .cloned()
        .ok_or_else(|| TaskWorktreeError::TaskNotFound(request.task_id.clone()))?;
    let task_slug = task_worktree_slug(&task.id);
    if task_slug.is_empty() {
        return Err(TaskWorktreeError::Invalid(format!(
            "task id {:?} cannot name a worktree branch or directory",
            task.id
        )));
    }
    let default_branch = request
        .branch
        .clone()
        .unwrap_or_else(|| format!("hodei/{task_slug}"));
    let worktrees_dir = match &request.worktrees_dir {
        Some(dir) => absolute_lexical(dir),
        None => {
            let parent = project
                .root
                .parent()
                .ok_or_else(|| {
                    TaskWorktreeError::Invalid(
                        "cannot derive the default worktrees directory from the project root"
                            .to_string(),
                    )
                })?
                .to_path_buf();
            let name = project
                .root
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "project".to_string());
            parent.join(format!("{}-worktrees", task_worktree_slug(&name)))
        }
    };
    // Resolve every source physically before touching anything: two
    // entries for one clone would contend for one physical resource.
    let mut resolved: Vec<(PathBuf, PathBuf, String)> = Vec::new();
    for repo in &request.repos {
        let identity = crate::project::checkout_identity_at(&repo.source).ok_or_else(|| {
            TaskWorktreeError::Invalid(format!(
                "repository {} is not inside a Git work tree",
                repo.source.display()
            ))
        })?;
        let common = identity.common_dir.clone().ok_or_else(|| {
            TaskWorktreeError::Invalid(format!(
                "repository {} has no common Git directory",
                repo.source.display()
            ))
        })?;
        let toplevel = identity
            .worktree_root
            .clone()
            .unwrap_or_else(|| repo.source.clone());
        if resolved.iter().any(|(_, existing, _)| existing == &common) {
            return Err(TaskWorktreeError::Invalid(format!(
                "repository {} is the same physical clone as an earlier entry; each clone appears once",
                repo.source.display()
            )));
        }
        let branch = repo
            .branch
            .clone()
            .unwrap_or_else(|| default_branch.clone());
        if task_worktree_git_ok(
            &repo.source,
            &["check-ref-format", &format!("refs/heads/{branch}")],
        )
        .is_none()
        {
            return Err(TaskWorktreeError::Invalid(format!(
                "branch {branch:?} is not a valid branch name"
            )));
        }
        resolved.push((toplevel, common, branch));
    }
    // Another session's binding for this task is never disturbed:
    // refuse before claiming or creating anything when a computed
    // destination already belongs to a different session, and also
    // when the live reservation still matches that other session's
    // manifest — even past lease expiry, which never proves the
    // owning session stopped. Without this second check, starting
    // the same task in a different worktrees directory would mint
    // the succession and strand the owner's trees under a foreign
    // reservation that cleanup must then preserve. The owning
    // session itself is exempt and may resume (its expired lease
    // succeeds to the next generation through the claim store).
    let destinations: Vec<PathBuf> = resolved
        .iter()
        .map(|(toplevel, common, _)| {
            task_worktree_destination(&worktrees_dir, &task_slug, toplevel, common)
        })
        .collect();
    let live_claim = crate::claims::FileClaimStore::for_project(project).current(&task.id)?;
    for other in list_task_worktree_manifests(&primary_common, &task.id)? {
        if other.session_id == request.session_id {
            continue;
        }
        let overlaps = other.entries.iter().any(|entry| {
            destinations
                .iter()
                .any(|dest| same_path(&entry.worktree, dest))
        });
        let claim_still_binds_other = live_claim.as_ref().is_some_and(|held| {
            held.status == "active"
                && held.holder_subject.as_deref() == Some(other.actor.as_str())
                && held.generation == other.claim_generation
        });
        if overlaps || claim_still_binds_other {
            return Err(TaskWorktreeError::SessionMismatch(format!(
                "task {} worktrees already belong to session {} (actor {}, generation {}); refusing to change another agent's session",
                task.id, other.session_id, other.actor, other.claim_generation
            )));
        }
    }
    let manifest_path = task_worktree_manifest_path(&primary_common, &task.id, &request.session_id);
    // A binding owned by another actor refuses before any claim is
    // minted: even an expired lease is never used to take a session.
    if manifest_path.is_file() {
        let existing = load_task_worktree_manifest(&manifest_path)?;
        if existing.actor != request.actor.trim() {
            return Err(TaskWorktreeError::SessionMismatch(format!(
                "task {} session {} is bound to actor {}; refusing to change another agent's session",
                task.id, request.session_id, existing.actor
            )));
        }
    }
    let record = claim_task_worktree(
        project,
        &task,
        &request.actor,
        request.ttl_secs,
        request.now_unix,
    )?;
    let mut resumed = false;
    let mut manifest = if manifest_path.is_file() {
        resumed = true;
        let existing = load_task_worktree_manifest(&manifest_path)?;
        if existing.actor != request.actor.trim() {
            return Err(TaskWorktreeError::SessionMismatch(format!(
                "task {} session {} is bound to actor {}; refusing to change another agent's session",
                task.id, request.session_id, existing.actor
            )));
        }
        let existing_shape: Vec<(PathBuf, String)> = existing
            .entries
            .iter()
            .map(|entry| (entry.source_common_dir.clone(), entry.branch.clone()))
            .collect();
        let wanted_shape: Vec<(PathBuf, String)> = resolved
            .iter()
            .map(|(_, common, branch)| (common.clone(), branch.clone()))
            .collect();
        if existing_shape != wanted_shape {
            return Err(TaskWorktreeError::SessionMismatch(format!(
                "task {} session {} already reserves different repositories or branches; refusing to change it",
                task.id, request.session_id
            )));
        }
        existing
    } else {
        TaskWorktreeManifest {
            version: 1,
            task_id: task.id.clone(),
            session_id: request.session_id.clone(),
            actor: request.actor.trim().to_string(),
            claim_scope: task.id.clone(),
            claim_generation: record.generation,
            primary_root: project.root.clone(),
            primary_common_dir: primary_common.clone(),
            entries: resolved
                .iter()
                .enumerate()
                .map(
                    |(index, (toplevel, common, branch))| TaskWorktreeManifestEntry {
                        source: toplevel.clone(),
                        source_common_dir: common.clone(),
                        worktree: destinations[index].clone(),
                        branch: branch.clone(),
                        status: TaskWorktreeEntryStatus::Pending,
                        error: None,
                    },
                )
                .collect(),
        }
    };
    manifest.claim_generation = record.generation;
    // The reservation is durable before the first tree exists.
    persist_task_worktree_manifest(&manifest)?;
    let mut reused: Vec<bool> = vec![false; manifest.entries.len()];
    let mut identity_ok: Vec<bool> = vec![false; manifest.entries.len()];
    for index in 0..manifest.entries.len() {
        let entry = manifest.entries[index].clone();
        match ensure_task_worktree_tree(&entry) {
            Ok(was_reused) => {
                reused[index] = was_reused;
                identity_ok[index] = true;
                manifest.entries[index].status = TaskWorktreeEntryStatus::Ready;
                manifest.entries[index].error = None;
            }
            Err(detail) => {
                manifest.entries[index].status = TaskWorktreeEntryStatus::Failed;
                manifest.entries[index].error = Some(detail);
                let report = start_report_from(&manifest, resumed, &reused, &identity_ok);
                persist_task_worktree_manifest(&manifest)?;
                return Err(TaskWorktreeError::PartialFailure(report));
            }
        }
        persist_task_worktree_manifest(&manifest)?;
    }
    // The reservation must still be ours when preparation completes.
    let store = crate::claims::FileClaimStore::for_project(project);
    let current = store.current(&manifest.claim_scope)?;
    let still_ours = current.as_ref().is_some_and(|held| {
        held.holder_subject.as_deref() == Some(request.actor.trim())
            && held.generation == manifest.claim_generation
            && held.status == "active"
    });
    if !still_ours {
        for entry in &mut manifest.entries {
            entry.status = TaskWorktreeEntryStatus::Failed;
            entry.error = Some(
                "the task reservation changed during preparation; trees are preserved and the start can be reviewed and resumed"
                    .to_string(),
            );
        }
        let report = start_report_from(&manifest, resumed, &reused, &identity_ok);
        persist_task_worktree_manifest(&manifest)?;
        return Err(TaskWorktreeError::PartialFailure(report));
    }
    Ok(start_report_from(&manifest, resumed, &reused, &identity_ok))
}

/// Classification of one bound tree at inspection time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskWorktreeClassification {
    /// Registered, identity-matching and clean.
    Ready,
    /// Registered and identity-matching, with uncommitted changes.
    Dirty,
    /// Not at the reserved path (moved, removed, or prunable).
    MovedOrMissing,
    /// Something exists there that is not this repository's tree.
    Foreign,
    /// Registered tree whose Git identity does not match the binding.
    IdentityMismatch,
    /// Already removed by an earlier confirmed cleanup.
    Removed,
}

impl TaskWorktreeClassification {
    /// Stable report label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Dirty => "dirty",
            Self::MovedOrMissing => "moved-or-missing",
            Self::Foreign => "foreign",
            Self::IdentityMismatch => "identity-mismatch",
            Self::Removed => "removed",
        }
    }
}

/// Inspection facts for one bound tree. Reading them changes nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeInspectionEntry {
    /// Manifest entry inspected.
    pub entry: TaskWorktreeManifestEntry,
    /// Whether the reserved path currently exists.
    pub exists: bool,
    /// Whether Git registers a worktree at the reserved path.
    pub registered: bool,
    /// Git lock reason of the registration, when locked.
    pub locked: Option<String>,
    /// Checkout identity captured at the tree, when resolvable.
    pub identity: Option<crate::project::CheckoutIdentity>,
    /// Whether identity matches source clone, root and branch.
    pub identity_ok: bool,
    /// Classification of the tree.
    pub classification: TaskWorktreeClassification,
    /// Human-readable classification detail.
    pub detail: String,
    /// Uncommitted entries (`git status --porcelain`), when clean-checked.
    pub dirty_entries: Vec<String>,
}

/// Reservation facts relevant to one binding at inspection time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeClaimInfo {
    /// Recorded holder subject, when a record exists.
    pub holder: Option<String>,
    /// Recorded generation, when a record exists.
    pub generation: Option<u64>,
    /// Recorded status (`active`/`released`), when a record exists.
    pub status: Option<String>,
    /// Lease expiry as Unix seconds, when a record exists.
    pub lease_expires_at_unix: Option<i64>,
    /// Whether the lease is active at inspection time.
    pub active: bool,
    /// Whether holder and generation still match the manifest.
    pub matches_manifest: bool,
    /// Whether the matching lease has expired without any confirmed
    /// stop; expiry alone never proves the session ended.
    pub expired_unconfirmed: bool,
}

/// Read-only inspection report of one task-worktree binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeInspectReport {
    /// Canonical task identifier.
    pub task_id: String,
    /// Declared session identifier.
    pub session_id: String,
    /// Declared local actor in the manifest.
    pub actor: String,
    /// Primary project root recorded in the manifest.
    pub primary_root: PathBuf,
    /// Reservation facts at inspection time.
    pub claim: TaskWorktreeClaimInfo,
    /// Per-repository inspections in manifest order.
    pub entries: Vec<TaskWorktreeInspectionEntry>,
}

fn task_worktree_claim_info(
    project: &crate::project::ProjectContext,
    manifest: &TaskWorktreeManifest,
    now_unix: i64,
) -> Result<TaskWorktreeClaimInfo, TaskWorktreeError> {
    let store = crate::claims::FileClaimStore::for_project(project);
    let record = store.current(&manifest.claim_scope)?;
    Ok(match record {
        Some(held) => {
            let matches = held.holder_subject.as_deref() == Some(manifest.actor.as_str())
                && held.generation == manifest.claim_generation
                && held.status == "active";
            TaskWorktreeClaimInfo {
                holder: held.holder_subject.clone(),
                generation: Some(held.generation),
                status: Some(held.status.clone()),
                lease_expires_at_unix: Some(held.lease_expires_at_unix),
                active: held.is_active_at(now_unix),
                matches_manifest: matches,
                expired_unconfirmed: matches && !held.is_active_at(now_unix),
            }
        }
        None => TaskWorktreeClaimInfo {
            holder: None,
            generation: None,
            status: None,
            lease_expires_at_unix: None,
            active: false,
            matches_manifest: false,
            expired_unconfirmed: false,
        },
    })
}

fn inspect_task_worktree_entry(entry: &TaskWorktreeManifestEntry) -> TaskWorktreeInspectionEntry {
    let registered_trees = registered_worktrees(&entry.source);
    let at_dest = registered_trees
        .iter()
        .find(|tree| same_path(&tree.path, &entry.worktree));
    let elsewhere = registered_trees.iter().any(|tree| {
        !same_path(&tree.path, &entry.worktree)
            && tree.branch.as_deref() == Some(entry.branch.as_str())
    });
    let exists = fs::symlink_metadata(&entry.worktree).is_ok();
    let base = |classification: TaskWorktreeClassification,
                detail: &str,
                identity: Option<crate::project::CheckoutIdentity>,
                identity_ok: bool,
                dirty_entries: Vec<String>,
                locked: Option<String>| {
        TaskWorktreeInspectionEntry {
            entry: entry.clone(),
            exists,
            registered: at_dest.is_some(),
            locked,
            identity,
            identity_ok,
            classification,
            detail: detail.to_string(),
            dirty_entries,
        }
    };
    if entry.status == TaskWorktreeEntryStatus::Removed {
        return base(
            TaskWorktreeClassification::Removed,
            "already removed by an earlier confirmed cleanup",
            None,
            false,
            Vec::new(),
            None,
        );
    }
    if !exists {
        let detail = if at_dest.is_some() || elsewhere {
            "the reserved path is gone but Git still knows the tree under the reserved branch; it was moved or removed and is preserved untouched"
        } else {
            "the reserved path does not exist and no matching registration remains"
        };
        return base(
            TaskWorktreeClassification::MovedOrMissing,
            detail,
            None,
            false,
            Vec::new(),
            None,
        );
    }
    let Some(found) = at_dest else {
        return base(
            TaskWorktreeClassification::Foreign,
            "the reserved path exists but is not a registered worktree of the source repository; preserved untouched",
            crate::project::checkout_identity_at(&entry.worktree),
            false,
            Vec::new(),
            None,
        );
    };
    if found.prunable.is_some() {
        return base(
            TaskWorktreeClassification::MovedOrMissing,
            "Git reports the registration as prunable; the tree was moved or removed and is preserved untouched",
            None,
            false,
            Vec::new(),
            found.locked.clone(),
        );
    }
    let identity = crate::project::checkout_identity_at(&entry.worktree);
    let identity_ok = identity.as_ref().is_some_and(|captured| {
        captured.common_dir.as_deref() == Some(entry.source_common_dir.as_path())
            && captured.branch.as_deref() == Some(entry.branch.as_str())
            && captured
                .worktree_root
                .as_ref()
                .is_some_and(|root| same_path(root, &entry.worktree))
    });
    if !identity_ok {
        return base(
            TaskWorktreeClassification::IdentityMismatch,
            "the registered tree no longer matches the reserved clone, root or branch",
            identity,
            false,
            Vec::new(),
            found.locked.clone(),
        );
    }
    let dirty_entries: Vec<String> =
        task_worktree_git_ok(&entry.worktree, &["status", "--porcelain"])
            .map(|text| {
                text.lines()
                    .filter(|line| !line.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
    if dirty_entries.is_empty() {
        base(
            TaskWorktreeClassification::Ready,
            "registered, identity-matching and clean",
            identity,
            true,
            dirty_entries,
            found.locked.clone(),
        )
    } else {
        base(
            TaskWorktreeClassification::Dirty,
            "the tree has uncommitted changes and is preserved untouched",
            identity,
            true,
            dirty_entries,
            found.locked.clone(),
        )
    }
}

/// Inspects one manifest without changing anything: identity is
/// verified from each prepared folder through the pinned checkout
/// facts, and the live reservation is reported as found.
pub fn inspect_task_worktree_manifest(
    project: &crate::project::ProjectContext,
    manifest: &TaskWorktreeManifest,
    now_unix: i64,
) -> Result<TaskWorktreeInspectReport, TaskWorktreeError> {
    let claim = task_worktree_claim_info(project, manifest, now_unix)?;
    Ok(TaskWorktreeInspectReport {
        task_id: manifest.task_id.clone(),
        session_id: manifest.session_id.clone(),
        actor: manifest.actor.clone(),
        primary_root: manifest.primary_root.clone(),
        claim,
        entries: manifest
            .entries
            .iter()
            .map(inspect_task_worktree_entry)
            .collect(),
    })
}

fn find_task_worktree_manifest(
    project: &crate::project::ProjectContext,
    task_id: &str,
    session_id: Option<&str>,
) -> Result<TaskWorktreeManifest, TaskWorktreeError> {
    let common = primary_common_dir(project)?;
    let mut manifests = list_task_worktree_manifests(&common, task_id)?;
    if let Some(session) = session_id {
        manifests.retain(|manifest| manifest.session_id == session);
        return manifests
            .into_iter()
            .next()
            .ok_or_else(|| TaskWorktreeError::ManifestNotFound {
                task_id: task_id.to_string(),
                session_id: Some(session.to_string()),
            });
    }
    match manifests.len() {
        0 => Err(TaskWorktreeError::ManifestNotFound {
            task_id: task_id.to_string(),
            session_id: None,
        }),
        1 => manifests.pop().map(Ok).unwrap_or_else(|| {
            Err(TaskWorktreeError::ManifestNotFound {
                task_id: task_id.to_string(),
                session_id: None,
            })
        }),
        _ => {
            let mut sessions: Vec<String> =
                manifests.iter().map(|m| m.session_id.clone()).collect();
            sessions.sort();
            Err(TaskWorktreeError::AmbiguousSessions {
                task_id: task_id.to_string(),
                sessions,
            })
        }
    }
}

/// Inspects the binding of one task (and session, when named) as
/// discoverable from `project`'s clone.
pub fn inspect_task_worktrees(
    project: &crate::project::ProjectContext,
    task_id: &str,
    session_id: Option<&str>,
    now_unix: i64,
) -> Result<TaskWorktreeInspectReport, TaskWorktreeError> {
    let manifest = find_task_worktree_manifest(project, task_id, session_id)?;
    inspect_task_worktree_manifest(project, &manifest, now_unix)
}

/// What a cleanup would do with one bound tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskWorktreeCleanupDecision {
    /// Remove through `git worktree remove` (never `--force`).
    Remove,
    /// Preserve: uncommitted changes are present.
    PreserveDirty,
    /// Preserve: the tree moved, vanished, or is prunable.
    PreserveMovedOrMissing,
    /// Preserve: foreign files or an identity mismatch.
    PreserveForeign,
    /// Preserve: Git reports the worktree as locked.
    PreserveLocked,
    /// Preserve: the reservation belongs to another session/actor
    /// (or no longer matches); expiry never releases it.
    PreserveActiveSession,
    /// Preserve: Git refused the removal despite the preview.
    PreserveRemoveFailed,
}

impl TaskWorktreeCleanupDecision {
    /// Stable report label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Remove => "remove",
            Self::PreserveDirty => "preserve-dirty",
            Self::PreserveMovedOrMissing => "preserve-moved-or-missing",
            Self::PreserveForeign => "preserve-foreign",
            Self::PreserveLocked => "preserve-locked",
            Self::PreserveActiveSession => "preserve-active-session",
            Self::PreserveRemoveFailed => "preserve-remove-failed",
        }
    }
}

/// One cleanup decision with its inspection detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeCleanupEntry {
    /// Inspected entry this decision covers.
    pub inspection: TaskWorktreeInspectionEntry,
    /// Decision taken (or previewed).
    pub decision: TaskWorktreeCleanupDecision,
    /// Human-readable reason.
    pub detail: String,
    /// Whether this call actually removed the tree.
    pub removed: bool,
}

/// Outcome of a task-worktree cleanup, preview or confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeCleanupReport {
    /// Canonical task identifier.
    pub task_id: String,
    /// Declared session identifier.
    pub session_id: String,
    /// Actor that requested the cleanup.
    pub actor: String,
    /// Whether removal was explicitly confirmed (`--yes`).
    pub confirmed: bool,
    /// Whether the own-session reservation was released.
    pub claim_released: bool,
    /// Why the reservation was kept, when it was.
    pub claim_note: Option<String>,
    /// Per-tree decisions.
    pub entries: Vec<TaskWorktreeCleanupEntry>,
    /// Reservation facts before any release.
    pub claim: TaskWorktreeClaimInfo,
}

impl TaskWorktreeCleanupReport {
    /// Whether every bound tree is gone (removed now or earlier).
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.entries.iter().all(|entry| {
            entry.decision == TaskWorktreeCleanupDecision::Remove && entry.removed_or_prior()
        })
    }
}

impl TaskWorktreeCleanupEntry {
    fn removed_or_prior(&self) -> bool {
        self.removed || self.inspection.entry.status == TaskWorktreeEntryStatus::Removed
    }
}

/// Request for a task-worktree cleanup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktreeCleanupRequest {
    /// Task identifier as shown to the user.
    pub task_id: String,
    /// Declared session identifier owning the binding.
    pub session_id: String,
    /// Actor requesting the cleanup; must own the binding.
    pub actor: String,
    /// Explicit confirmation to remove; preview otherwise.
    pub confirm: bool,
    /// Current time as Unix seconds (injected for determinism).
    pub now_unix: i64,
}

fn cleanup_decision_for(
    inspection: &TaskWorktreeInspectionEntry,
    claim: &TaskWorktreeClaimInfo,
) -> (TaskWorktreeCleanupDecision, String) {
    if inspection.entry.status == TaskWorktreeEntryStatus::Removed {
        return (
            TaskWorktreeCleanupDecision::Remove,
            "already removed by an earlier confirmed cleanup".to_string(),
        );
    }
    if !claim.matches_manifest {
        let detail = match (&claim.holder, claim.generation) {
            (Some(holder), Some(generation)) => format!(
                "the reservation is held by {holder} (generation {generation}); preserved without releasing another session"
            ),
            _ => "no reservation matches this binding; preserved without releasing anything"
                .to_string(),
        };
        return (TaskWorktreeCleanupDecision::PreserveActiveSession, detail);
    }
    match inspection.classification {
        TaskWorktreeClassification::Ready => {
            if let Some(reason) = &inspection.locked {
                (
                    TaskWorktreeCleanupDecision::PreserveLocked,
                    format!("Git reports the worktree as locked ({reason}); preserved"),
                )
            } else {
                (
                    TaskWorktreeCleanupDecision::Remove,
                    "registered, identity-matching and clean".to_string(),
                )
            }
        }
        TaskWorktreeClassification::Dirty => (
            TaskWorktreeCleanupDecision::PreserveDirty,
            inspection.detail.clone(),
        ),
        TaskWorktreeClassification::MovedOrMissing => (
            TaskWorktreeCleanupDecision::PreserveMovedOrMissing,
            inspection.detail.clone(),
        ),
        TaskWorktreeClassification::Removed => (
            TaskWorktreeCleanupDecision::Remove,
            inspection.detail.clone(),
        ),
        TaskWorktreeClassification::Foreign | TaskWorktreeClassification::IdentityMismatch => (
            TaskWorktreeCleanupDecision::PreserveForeign,
            inspection.detail.clone(),
        ),
    }
}

/// Cleans up one binding with an explicit preview/confirm split.
///
/// Without confirmation this only previews: nothing is removed and
/// the reservation is never released, not even on lease expiry. With
/// confirmation, only trees classified removable are removed through
/// `git worktree remove` (no `--force`); dirty, moved, foreign,
/// locked and other-session trees are preserved with their reason.
/// The own reservation is released only when every tree is gone, and
/// a preserved tree keeps both its manifest entry and the
/// reservation so the session can resume.
pub fn cleanup_task_worktree_manifest(
    project: &crate::project::ProjectContext,
    manifest: &TaskWorktreeManifest,
    request: &TaskWorktreeCleanupRequest,
) -> Result<TaskWorktreeCleanupReport, TaskWorktreeError> {
    if request.actor.trim() != manifest.actor {
        return Err(TaskWorktreeError::SessionMismatch(format!(
            "cleanup actor {:?} does not own task {} session {}; nothing was changed",
            request.actor.trim(),
            manifest.task_id,
            manifest.session_id
        )));
    }
    if request.session_id != manifest.session_id {
        return Err(TaskWorktreeError::SessionMismatch(format!(
            "cleanup session {:?} does not match the binding of task {}; nothing was changed",
            request.session_id, manifest.task_id
        )));
    }
    let inspection = inspect_task_worktree_manifest(project, manifest, request.now_unix)?;
    let claim_before = inspection.claim.clone();
    let mut entries: Vec<TaskWorktreeCleanupEntry> = inspection
        .entries
        .iter()
        .map(|item| {
            let (decision, detail) = cleanup_decision_for(item, &claim_before);
            TaskWorktreeCleanupEntry {
                inspection: item.clone(),
                decision,
                detail,
                removed: false,
            }
        })
        .collect();
    if !request.confirm {
        return Ok(TaskWorktreeCleanupReport {
            task_id: manifest.task_id.clone(),
            session_id: manifest.session_id.clone(),
            actor: request.actor.trim().to_string(),
            confirmed: false,
            claim_released: false,
            claim_note: Some(
                "preview only: nothing was removed and the reservation stands".to_string(),
            ),
            entries,
            claim: claim_before,
        });
    }
    for entry in &mut entries {
        if entry.decision != TaskWorktreeCleanupDecision::Remove
            || entry.inspection.entry.status == TaskWorktreeEntryStatus::Removed
        {
            continue;
        }
        match task_worktree_git_run(
            &entry.inspection.entry.source,
            &[
                "worktree",
                "remove",
                entry.inspection.entry.worktree.to_str().unwrap_or_default(),
            ],
        ) {
            Ok(_) => entry.removed = true,
            Err(detail) => {
                entry.decision = TaskWorktreeCleanupDecision::PreserveRemoveFailed;
                entry.detail = format!("git worktree remove refused: {detail}");
            }
        }
    }
    let all_gone = entries.iter().all(|entry| {
        entry.decision == TaskWorktreeCleanupDecision::Remove && entry.removed_or_prior()
    });
    let (claim_released, claim_note) = if !all_gone {
        (
            false,
            Some(
                "preserved trees keep the reservation; it is released only when every tree is gone"
                    .to_string(),
            ),
        )
    } else {
        let store = crate::claims::FileClaimStore::for_project(project);
        let principal = local_task_worktree_principal(&manifest.actor)?;
        let token = hodei_boards_core::ClaimToken::new(
            &manifest.claim_scope,
            hodei_boards_core::PROVIDER_COMPATIBLE_FILE,
            &principal,
            manifest.claim_generation,
        );
        match store.release(&token) {
            Ok(_) => (true, None),
            Err(error) => (
                false,
                Some(format!(
                    "trees are removed but releasing the reservation failed ({error}); the binding is kept for a retry"
                )),
            ),
        }
    };
    let mut next_manifest = manifest.clone();
    if claim_released {
        remove_task_worktree_manifest_files(manifest);
    } else {
        next_manifest.entries = entries
            .iter()
            .filter(|entry| {
                !(entry.decision == TaskWorktreeCleanupDecision::Remove && entry.removed)
            })
            .map(|entry| {
                let mut kept = entry.inspection.entry.clone();
                if entry.removed_or_prior() {
                    kept.status = TaskWorktreeEntryStatus::Removed;
                }
                kept
            })
            .collect();
        if all_gone && !next_manifest.entries.is_empty() {
            for kept in &mut next_manifest.entries {
                kept.status = TaskWorktreeEntryStatus::Removed;
            }
        }
        persist_task_worktree_manifest(&next_manifest)?;
    }
    Ok(TaskWorktreeCleanupReport {
        task_id: manifest.task_id.clone(),
        session_id: manifest.session_id.clone(),
        actor: request.actor.trim().to_string(),
        confirmed: true,
        claim_released,
        claim_note,
        entries,
        claim: claim_before,
    })
}

/// Cleans up the binding discoverable from `project`'s clone.
pub fn cleanup_task_worktrees(
    project: &crate::project::ProjectContext,
    request: &TaskWorktreeCleanupRequest,
) -> Result<TaskWorktreeCleanupReport, TaskWorktreeError> {
    validate_task_worktree_session(&request.session_id)?;
    let manifest =
        find_task_worktree_manifest(project, &request.task_id, Some(&request.session_id))?;
    cleanup_task_worktree_manifest(project, &manifest, request)
}

/// Versioned JSON form of a start report.
#[must_use]
pub fn task_worktree_start_json(report: &TaskWorktreeStartReport) -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "taskId": report.task_id,
        "sessionId": report.session_id,
        "actor": report.actor,
        "claimScope": report.claim_scope,
        "claimGeneration": report.claim_generation,
        "resumed": report.resumed,
        "complete": report.entries.iter().all(|e| e.status == TaskWorktreeEntryStatus::Ready),
        "entries": report.entries.iter().map(|entry| serde_json::json!({
            "source": entry.source,
            "sourceCommonDir": entry.source_common_dir,
            "worktree": entry.worktree,
            "branch": entry.branch,
            "status": entry.status.as_str(),
            "reused": entry.reused,
            "identityOk": entry.identity_ok,
            "error": entry.error,
        })).collect::<Vec<_>>(),
    })
}

/// Plain-text form of a start report.
#[must_use]
pub fn render_task_worktree_start_plain(report: &TaskWorktreeStartReport) -> String {
    let mut text = format!(
        "Task worktrees for {} session {} (actor {}, generation {}{}):\n",
        report.task_id,
        report.session_id,
        report.actor,
        report.claim_generation,
        if report.resumed { ", resumed" } else { "" }
    );
    for entry in &report.entries {
        text.push_str(&format!(
            "  {} [{}] {} from {}\n",
            entry.worktree.display(),
            entry.branch,
            entry.status.as_str(),
            entry.source.display()
        ));
        if entry.reused {
            text.push_str("    reused existing tree\n");
        }
        if let Some(error) = &entry.error {
            text.push_str(&format!("    error: {error}\n"));
        }
    }
    text
}

fn task_worktree_claim_json(claim: &TaskWorktreeClaimInfo) -> serde_json::Value {
    serde_json::json!({
        "holder": claim.holder,
        "generation": claim.generation,
        "status": claim.status,
        "leaseExpiresAtUnix": claim.lease_expires_at_unix,
        "active": claim.active,
        "matchesManifest": claim.matches_manifest,
        "expiredUnconfirmed": claim.expired_unconfirmed,
    })
}

fn task_worktree_identity_json(
    identity: &Option<crate::project::CheckoutIdentity>,
) -> serde_json::Value {
    match identity {
        Some(captured) => serde_json::json!({
            "worktreeRoot": captured.worktree_root,
            "gitDir": captured.git_dir,
            "commonDir": captured.common_dir,
            "branch": captured.branch,
            "headRef": captured.head_ref,
            "detached": captured.detached,
        }),
        None => serde_json::Value::Null,
    }
}

/// Versioned JSON form of an inspect report.
#[must_use]
pub fn task_worktree_inspect_json(report: &TaskWorktreeInspectReport) -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "taskId": report.task_id,
        "sessionId": report.session_id,
        "actor": report.actor,
        "primaryRoot": report.primary_root,
        "claim": task_worktree_claim_json(&report.claim),
        "entries": report.entries.iter().map(|entry| serde_json::json!({
            "source": entry.entry.source,
            "sourceCommonDir": entry.entry.source_common_dir,
            "worktree": entry.entry.worktree,
            "branch": entry.entry.branch,
            "status": entry.entry.status.as_str(),
            "exists": entry.exists,
            "registered": entry.registered,
            "locked": entry.locked,
            "identity": task_worktree_identity_json(&entry.identity),
            "identityOk": entry.identity_ok,
            "classification": entry.classification.as_str(),
            "detail": entry.detail,
            "dirtyEntries": entry.dirty_entries,
        })).collect::<Vec<_>>(),
    })
}

/// Plain-text form of an inspect report.
#[must_use]
pub fn render_task_worktree_inspect_plain(report: &TaskWorktreeInspectReport) -> String {
    let mut text = format!(
        "Task worktrees for {} session {} (actor {}):\n",
        report.task_id, report.session_id, report.actor
    );
    text.push_str(&format!(
        "  Claim: holder {}, generation {}, status {}, active {}, expired-unconfirmed {}\n",
        report.claim.holder.as_deref().unwrap_or("-"),
        report
            .claim
            .generation
            .map(|g| g.to_string())
            .unwrap_or_else(|| "-".to_string()),
        report.claim.status.as_deref().unwrap_or("-"),
        report.claim.active,
        report.claim.expired_unconfirmed
    ));
    for entry in &report.entries {
        text.push_str(&format!(
            "  {} [{}] {}: {}\n",
            entry.entry.worktree.display(),
            entry.entry.branch,
            entry.classification.as_str(),
            entry.detail
        ));
        if let Some(identity) = &entry.identity {
            text.push_str(&format!(
                "    identity: common {}, git dir {}, branch {}\n",
                identity
                    .common_dir
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "-".to_string()),
                identity
                    .git_dir
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "-".to_string()),
                identity.branch.as_deref().unwrap_or("-")
            ));
        }
        for dirty in &entry.dirty_entries {
            text.push_str(&format!("    dirty: {dirty}\n"));
        }
    }
    text
}

/// Versioned JSON form of a cleanup report.
#[must_use]
pub fn task_worktree_cleanup_json(report: &TaskWorktreeCleanupReport) -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "taskId": report.task_id,
        "sessionId": report.session_id,
        "actor": report.actor,
        "confirmed": report.confirmed,
        "complete": report.is_complete(),
        "claimReleased": report.claim_released,
        "claimNote": report.claim_note,
        "claim": task_worktree_claim_json(&report.claim),
        "entries": report.entries.iter().map(|entry| serde_json::json!({
            "source": entry.inspection.entry.source,
            "worktree": entry.inspection.entry.worktree,
            "branch": entry.inspection.entry.branch,
            "classification": entry.inspection.classification.as_str(),
            "decision": entry.decision.as_str(),
            "detail": entry.detail,
            "removed": entry.removed,
        })).collect::<Vec<_>>(),
    })
}

/// Plain-text form of a cleanup report.
#[must_use]
pub fn render_task_worktree_cleanup_plain(report: &TaskWorktreeCleanupReport) -> String {
    let mut text = format!(
        "Task worktree cleanup for {} session {} ({}{}):\n",
        report.task_id,
        report.session_id,
        report.actor,
        if report.confirmed {
            ", confirmed"
        } else {
            ", preview"
        }
    );
    for entry in &report.entries {
        text.push_str(&format!(
            "  {} [{}] {}: {}\n",
            entry.inspection.entry.worktree.display(),
            entry.inspection.entry.branch,
            entry.decision.as_str(),
            entry.detail
        ));
    }
    if let Some(note) = &report.claim_note {
        text.push_str(&format!("  Claim: {note}\n"));
    } else if report.claim_released {
        text.push_str("  Claim: released\n");
    }
    text
}

/// Schema version of the import preview report (HDB-96).
pub const IMPORT_PREVIEW_SCHEMA_VERSION: u32 = 1;

/// Directories pruned as one explained exclusion instead of walked:
/// version-control internals and generated build output are never
/// import source, and descending into them would pin files that no
/// import could carry.
const IMPORT_EXCLUDED_DIRS: [&str; 5] = [".git", "target", "node_modules", ".venv", "__pycache__"];

/// Extensions classified as scripts: inventoried by path and hash,
/// never executed by a preview.
const IMPORT_SCRIPT_EXTENSIONS: [&str; 7] = ["sh", "bash", "zsh", "ps1", "py", "pl", "rb"];

/// Kind of one element found by an import preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportElementKind {
    /// A backlog task record (active, archived or draft).
    Task,
    /// A backlog decision record.
    Decision,
    /// A backlog document record (managed ID or ordinary Markdown file).
    Document,
    /// A backlog milestone record.
    Milestone,
    /// An agent instruction file (`AGENTS.md` and peers).
    Instruction,
    /// A skill file under a `skills` folder or named `SKILL.md`.
    Skill,
    /// A script file: inventoried, never executed.
    Script,
    /// Any other project file.
    File,
}

impl ImportElementKind {
    /// Stable machine-readable name of this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Decision => "decision",
            Self::Document => "document",
            Self::Milestone => "milestone",
            Self::Instruction => "instruction",
            Self::Skill => "skill",
            Self::Script => "script",
            Self::File => "file",
        }
    }

    fn is_record(self) -> bool {
        matches!(
            self,
            Self::Task | Self::Decision | Self::Document | Self::Milestone
        )
    }
}

/// Where an inventoried element belongs in a future import.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportAssignment {
    /// Importable source from the previewed root.
    Source,
    /// A private artifact: identified by path and fingerprint only,
    /// its content never enters the report.
    PrivateReference,
    /// Present on disk but explained as not importable source.
    Excluded,
}

impl ImportAssignment {
    /// Stable machine-readable name of this assignment.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::PrivateReference => "private-reference",
            Self::Excluded => "excluded",
        }
    }
}

/// Git revision pinned by a preview: the HEAD commit, branch and
/// dirty state observed at the previewed root. All three are `None`
/// when the root is not inside a Git work tree, so a plain folder
/// preview still pins its content by fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceRevision {
    /// Full HEAD commit SHA, when Git can name one.
    pub commit: Option<String>,
    /// Short branch name when HEAD is attached, else `None`.
    pub branch: Option<String>,
    /// Whether the work tree had uncommitted or untracked changes.
    pub dirty: Option<bool>,
}

/// One inventoried element of the previewed source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportElement {
    /// Source label: `source` for a single project, the manifest key
    /// for a workspace member, or `workspace` for records and root files.
    pub origin: String,
    /// Element kind.
    pub kind: ImportElementKind,
    /// Record ID for tasks, decisions, documents and milestones;
    /// the display path for every other kind.
    pub id: String,
    /// Path relative to the previewed root (prefixed with the project
    /// key inside a workspace), forward slashes. Never absolute.
    pub path: String,
    /// SHA-256 fingerprint of the exact file bytes; `None` for
    /// pruned directories and unfollowed symlinks.
    pub fingerprint: Option<String>,
    /// Source, private-reference or explained-exclusion assignment.
    pub assignment: ImportAssignment,
    /// Deterministic explanation of the assignment.
    pub reason: String,
}

/// Kind of a structured reference between records or to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportLinkKind {
    /// Task dependency on another task ID.
    Dependency,
    /// Parent task reference.
    ParentTask,
    /// Subtask reference.
    Subtask,
    /// Documentation entry naming a document ID or path.
    Documentation,
    /// Milestone ID or title named by a task.
    Milestone,
    /// Decision named by a question, supersession or promotion link.
    Decision,
    /// Task named as the source question of a promoted decision.
    DecisionSourceTask,
    /// External reference (URL or HRN): never fetched, never broken.
    ExternalReference,
    /// Relative file path named by a task reference.
    FileReference,
    /// File path recorded as modified by a task.
    ModifiedFile,
}

impl ImportLinkKind {
    /// Stable machine-readable name of this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dependency => "dependency",
            Self::ParentTask => "parent_task",
            Self::Subtask => "subtask",
            Self::Documentation => "documentation",
            Self::Milestone => "milestone",
            Self::Decision => "decision",
            Self::DecisionSourceTask => "decision_source_task",
            Self::ExternalReference => "external_reference",
            Self::FileReference => "file_reference",
            Self::ModifiedFile => "modified_file",
        }
    }
}

/// One structured reference found in the source, resolved against
/// the inventory (and, for file paths, the destination tree).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportLink {
    /// Record ID of the element carrying the reference.
    pub from_id: String,
    /// Display path of the element carrying the reference.
    pub from_path: String,
    /// Reference kind.
    pub kind: ImportLinkKind,
    /// Target as written, normalized; URL userinfo is redacted and
    /// an out-of-tree absolute path keeps only its file name.
    pub target: String,
    /// Whether the target lives outside the inventoried trees.
    pub external: bool,
    /// Whether the target resolved inside the inventoried trees
    /// (always true for external references, which are not fetched).
    pub resolved: bool,
}

/// Whether two elements claim the same identity in conflict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImportCollisionKind {
    /// Two source records claim the same kind and ID.
    DuplicateId,
    /// Two source records of any kind share one fingerprint under
    /// different IDs.
    DuplicateFingerprint,
    /// A source record ID already exists in the destination with
    /// different content.
    DestinationConflict,
}

impl ImportCollisionKind {
    /// Stable machine-readable name of this kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DuplicateId => "duplicate_id",
            Self::DuplicateFingerprint => "duplicate_fingerprint",
            Self::DestinationConflict => "destination_conflict",
        }
    }
}

/// One element participating in a collision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportCollisionEntry {
    /// Origin of the element inside its tree: `source` or the
    /// workspace member key for source elements; destination
    /// elements are labelled `destination` (with member key).
    pub origin: String,
    /// Display path inside its tree.
    pub path: String,
    /// Record ID claimed by the element.
    pub id: String,
    /// SHA-256 fingerprint of the element bytes, when read.
    pub fingerprint: Option<String>,
}

/// A set of elements claiming one identity in conflict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportCollision {
    /// Why these elements collide.
    pub kind: ImportCollisionKind,
    /// Colliding identity: kind and normalized ID, or the shared
    /// fingerprint for duplicate-fingerprint collisions.
    pub key: String,
    /// Participating elements, sorted by origin and path.
    pub entries: Vec<ImportCollisionEntry>,
}

/// Failure of an import preview or of its freshness check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportPreviewError {
    /// The caller input is invalid (missing root, not a project
    /// or workspace root, unreadable manifest, ...).
    InvalidInput(String),
    /// A filesystem operation failed while reading the trees.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system (or storage) message.
        message: String,
    },
    /// The trees changed after the preview was pinned: the pinned
    /// base no longer describes them and a new preview is required.
    Stale {
        /// Element paths present now but absent from the preview.
        added: Vec<String>,
        /// Element paths pinned by the preview but absent now.
        removed: Vec<String>,
        /// Element paths whose content or identity changed.
        changed: Vec<String>,
        /// Whether a pinned Git revision moved.
        revision_changed: bool,
    },
}

impl std::fmt::Display for ImportPreviewError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput(message) => {
                write!(formatter, "invalid import preview input: {message}")
            }
            Self::Io { path, message } => write!(formatter, "cannot read {path}: {message}"),
            Self::Stale {
                added,
                removed,
                changed,
                revision_changed,
            } => {
                write!(
                    formatter,
                    "the source changed after the import preview; run a new preview before importing"
                )?;
                if *revision_changed {
                    write!(formatter, " (pinned revision moved)")?;
                }
                if !added.is_empty() {
                    write!(formatter, "; added: {}", added.join(", "))?;
                }
                if !removed.is_empty() {
                    write!(formatter, "; removed: {}", removed.join(", "))?;
                }
                if !changed.is_empty() {
                    write!(formatter, "; changed: {}", changed.join(", "))?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for ImportPreviewError {}

fn import_io(path: &Path, error: &std::io::Error) -> ImportPreviewError {
    ImportPreviewError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// Read-only import preview pinned to one exact source revision.
///
/// Building a preview reads the source tree (and the destination
/// tree when one is given) and writes nothing anywhere: no file in
/// either tree is created, modified or deleted, no script found in
/// the trees is executed, and no file content is copied into the
/// report. Elements carry only their kind, record ID, relative
/// path, SHA-256 fingerprint and an explained assignment. The
/// overall `fingerprint` pins the revision plus every element, so
/// repeating the preview over the same base yields the same report
/// byte for byte, and any later change is detected by
/// [`ensure_import_preview_current`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportPreview {
    /// Report schema version.
    pub schema_version: u32,
    /// Git revision pinned at the source root.
    pub source_revision: SourceRevision,
    /// Git revision pinned at the destination root, when given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination_revision: Option<SourceRevision>,
    /// Fingerprint of the destination inventory, when given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination_fingerprint: Option<String>,
    /// Inventoried source elements, sorted by path.
    pub elements: Vec<ImportElement>,
    /// Identity collisions inside the source and against the destination.
    pub collisions: Vec<ImportCollision>,
    /// Structured references whose target is absent from the trees.
    pub broken_links: Vec<ImportLink>,
    /// Every structured reference found, sorted deterministically.
    pub links: Vec<ImportLink>,
    /// SHA-256 over the pinned revisions and every inventoried
    /// element: the base a later import must still match.
    pub fingerprint: String,
}

impl ImportPreview {
    /// Whether any collision was found.
    #[must_use]
    pub fn has_collisions(&self) -> bool {
        !self.collisions.is_empty()
    }

    /// Whether any internal reference points at an absent element.
    #[must_use]
    pub fn has_broken_links(&self) -> bool {
        !self.broken_links.is_empty()
    }

    /// JSON value form of this report.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// Deterministic pretty JSON form, ending with a newline.
    /// Repeating a preview over the same base renders these exact
    /// bytes again: element, collision and link order is stable
    /// and no timestamp is part of the compared content.
    #[must_use]
    pub fn render_json(&self) -> String {
        match serde_json::to_string_pretty(self) {
            Ok(text) => format!("{text}\n"),
            Err(_) => self.render_plain(),
        }
    }

    /// Deterministic plain-text form of this report.
    #[must_use]
    pub fn render_plain(&self) -> String {
        let mut text = format!(
            "Import preview (schema {}):\nSource revision: {}\n",
            self.schema_version,
            revision_line(&self.source_revision)
        );
        if let Some(revision) = &self.destination_revision {
            text.push_str(&format!(
                "Destination revision: {}\n",
                revision_line(revision)
            ));
        }
        text.push_str(&format!("Fingerprint: {}\n", self.fingerprint));
        let (mut source, mut private, mut excluded) = (0u64, 0u64, 0u64);
        for element in &self.elements {
            match element.assignment {
                ImportAssignment::Source => source += 1,
                ImportAssignment::PrivateReference => private += 1,
                ImportAssignment::Excluded => excluded += 1,
            }
        }
        text.push_str(&format!(
            "Elements: {} (source {}, private-reference {}, excluded {})\n",
            self.elements.len(),
            source,
            private,
            excluded
        ));
        for element in &self.elements {
            text.push_str(&format!(
                "  {} [{}] id={} fingerprint={} assignment={} reason={}\n",
                element.path,
                element.kind.as_str(),
                element.id,
                element.fingerprint.as_deref().unwrap_or("-"),
                element.assignment.as_str(),
                element.reason
            ));
        }
        text.push_str(&format!("Collisions: {}\n", self.collisions.len()));
        for collision in &self.collisions {
            let entries: Vec<String> = collision
                .entries
                .iter()
                .map(|entry| {
                    format!(
                        "{}:{} id={} fingerprint={}",
                        entry.origin,
                        entry.path,
                        entry.id,
                        entry.fingerprint.as_deref().unwrap_or("-")
                    )
                })
                .collect();
            text.push_str(&format!(
                "  {} {}: {}\n",
                collision.kind.as_str(),
                collision.key,
                entries.join(", ")
            ));
        }
        text.push_str(&format!("Broken links: {}\n", self.broken_links.len()));
        for link in &self.broken_links {
            text.push_str(&format!(
                "  {} [{}] -> {}\n",
                link.from_path,
                link.kind.as_str(),
                link.target
            ));
        }
        let external = self.links.iter().filter(|link| link.external).count();
        text.push_str(&format!(
            "Links: {} (external {})\n",
            self.links.len(),
            external
        ));
        for link in &self.links {
            text.push_str(&format!(
                "  {} [{}] -> {} ({})\n",
                link.from_path,
                link.kind.as_str(),
                link.target,
                if link.external {
                    "external"
                } else if link.resolved {
                    "resolved"
                } else {
                    "broken"
                }
            ));
        }
        text
    }
}

fn revision_line(revision: &SourceRevision) -> String {
    format!(
        "commit {} branch {} dirty {}",
        revision.commit.as_deref().unwrap_or("-"),
        revision.branch.as_deref().unwrap_or("-"),
        match revision.dirty {
            Some(true) => "yes",
            Some(false) => "no",
            None => "-",
        }
    )
}

/// Previews importing `source_root` without altering either tree.
///
/// `source_root` is a backlog project root (resolved read-only like
/// [`open_project_readonly`], so working outside any Git tree plus
/// an exported `Backlog.md` folder composes here) or a workspace
/// root holding a `backlog-workspace.yml` manifest, in which case
/// the workspace records store and every member project are
/// inventoried under their project keys. `destination_root`, when
/// given, is inventoried read-only as well: record IDs already
/// present there with different content surface as collisions and
/// relative file references may resolve against it. A destination
/// that is not a backlog project yet (a plain product tree, or an
/// absent path) inventories as generic files or as an empty tree,
/// so previewing before any destination backlog exists stays
/// possible and creating the destination later reads as drift.
/// Nothing is
/// written, no inventoried script is executed, and private
/// artifacts contribute only their path and fingerprint.
///
/// # Errors
///
/// Returns [`ImportPreviewError::InvalidInput`] when a root is
/// missing or is neither a backlog project nor a workspace root,
/// and [`ImportPreviewError::Io`] when a tree cannot be read.
pub fn preview_import(
    source_root: &Path,
    destination_root: Option<&Path>,
) -> Result<ImportPreview, ImportPreviewError> {
    let source = inventory_root(source_root)?;
    let destination = match destination_root {
        Some(root) => Some(inventory_destination(root)?),
        None => None,
    };
    let links = build_import_links(&source.elements, destination.as_ref());
    let broken_links: Vec<ImportLink> = links
        .iter()
        .filter(|link| !link.external && !link.resolved)
        .cloned()
        .collect();
    let collisions = build_import_collisions(&source.elements, destination.as_ref());
    let destination_fingerprint = destination
        .as_ref()
        .map(|inventory| inventory.fingerprint.clone());
    let fingerprint = preview_fingerprint(&source, destination.as_ref());
    Ok(ImportPreview {
        schema_version: IMPORT_PREVIEW_SCHEMA_VERSION,
        source_revision: source.revision.clone(),
        destination_revision: destination
            .as_ref()
            .map(|inventory| inventory.revision.clone()),
        destination_fingerprint,
        elements: source
            .elements
            .iter()
            .map(|raw| raw.element.clone())
            .collect(),
        collisions,
        broken_links,
        links,
        fingerprint,
    })
}

/// Rejects `preview` when either pinned tree changed since it was built.
///
/// The trees are inventoried again read-only and the fresh
/// fingerprint and revisions are compared with the pinned ones.
///
/// # Errors
///
/// Returns [`ImportPreviewError::Stale`] naming the added, removed
/// and changed element paths when the base moved, so the caller
/// must run a new preview instead of importing from a stale pin.
/// Input and read failures match [`preview_import`].
pub fn ensure_import_preview_current(
    preview: &ImportPreview,
    source_root: &Path,
    destination_root: Option<&Path>,
) -> Result<(), ImportPreviewError> {
    let fresh = preview_import(source_root, destination_root)?;
    if fresh.fingerprint == preview.fingerprint
        && fresh.source_revision == preview.source_revision
        && fresh.destination_revision == preview.destination_revision
    {
        return Ok(());
    }
    let (added, removed, changed) = diff_element_maps(
        &element_map(&preview.elements),
        &element_map(&fresh.elements),
    );
    let (mut added, mut removed, mut changed) = (added, removed, changed);
    // Destination drift is reported on the same fields with a
    // `destination:` path prefix so the terms stay unambiguous.
    if preview.destination_revision.is_some() || fresh.destination_revision.is_some() {
        let (d_added, d_removed, d_changed) =
            diff_element_maps(&destination_map(preview), &destination_map(&fresh));
        added.extend(d_added);
        removed.extend(d_removed);
        changed.extend(d_changed);
        added.sort();
        removed.sort();
        changed.sort();
    }
    Err(ImportPreviewError::Stale {
        added,
        removed,
        changed,
        revision_changed: fresh.source_revision != preview.source_revision
            || fresh.destination_revision != preview.destination_revision,
    })
}

fn element_map(elements: &[ImportElement]) -> BTreeMap<String, String> {
    elements
        .iter()
        .map(|element| {
            (
                element.path.clone(),
                format!(
                    "{}|{}|{}|{}",
                    element.origin,
                    element.kind.as_str(),
                    element.id,
                    element.fingerprint.as_deref().unwrap_or("-")
                ),
            )
        })
        .collect()
}

fn destination_map(preview: &ImportPreview) -> BTreeMap<String, String> {
    // The destination inventory itself is not part of the report;
    // only its fingerprint is pinned. A destination-only drift is
    // therefore named by the fingerprint as one changed pseudo-path.
    match &preview.destination_fingerprint {
        Some(fingerprint) => {
            BTreeMap::from([("destination:<fingerprint>".to_string(), fingerprint.clone())])
        }
        None => BTreeMap::new(),
    }
}

fn diff_element_maps(
    pinned: &BTreeMap<String, String>,
    fresh: &BTreeMap<String, String>,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let added: Vec<String> = fresh
        .keys()
        .filter(|path| !pinned.contains_key(*path))
        .cloned()
        .collect();
    let removed: Vec<String> = pinned
        .keys()
        .filter(|path| !fresh.contains_key(*path))
        .cloned()
        .collect();
    let changed: Vec<String> = pinned
        .iter()
        .filter(|(path, value)| fresh.get(*path).is_some_and(|now| now != *value))
        .map(|(path, _)| path.clone())
        .collect();
    (added, removed, changed)
}

/// One inventoried element plus the parsed record kept only while
/// links are built. Parsed bodies never enter the report.
struct RawElement {
    element: ImportElement,
    base_rel: String,
    task: Option<crate::task::Task>,
    decision: Option<crate::decisions::Decision>,
    milestone_title: Option<String>,
    document_rel: Option<String>,
}

/// Inventory of one tree: public elements plus link-building aids.
struct Inventory {
    revision: SourceRevision,
    elements: Vec<RawElement>,
    fingerprint: String,
}

fn git_output_at(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Pins the Git revision at `root` without writing: `--no-optional-locks`
/// keeps even the index stat cache untouched.
fn source_revision_at(root: &Path) -> SourceRevision {
    let commit = git_output_at(root, &["rev-parse", "HEAD"])
        .filter(|value| value.len() >= 7 && value.chars().all(|ch| ch.is_ascii_hexdigit()));
    let branch = git_output_at(root, &["rev-parse", "--abbrev-ref", "HEAD"])
        .filter(|value| !value.is_empty() && value != "HEAD");
    let dirty = git_output_at(root, &["status", "--porcelain=v1"]).map(|value| !value.is_empty());
    SourceRevision {
        commit,
        branch,
        dirty,
    }
}

fn forward_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

fn relative_forward(base: &Path, path: &Path) -> String {
    path.strip_prefix(base)
        .map(forward_path)
        .unwrap_or_else(|_| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
}

fn path_segments(rel: &str) -> Vec<String> {
    if rel.is_empty() {
        Vec::new()
    } else {
        rel.split('/').map(str::to_string).collect()
    }
}

/// Reads one top-level scalar from a leading frontmatter block.
/// Only simple `key: value` lines count; nested or folded values
/// stay unread here and the full record parsers own those shapes.
fn import_frontmatter_scalar(content: &str, key: &str) -> Option<String> {
    let mut lines = content.lines();
    if lines.next()?.trim_end_matches('\r') != "---" {
        return None;
    }
    for raw in lines {
        let line = raw.trim_end_matches('\r');
        if line == "---" {
            break;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        let Some(colon) = line.find(':') else {
            continue;
        };
        if line[..colon].trim() != key {
            continue;
        }
        let value = line[colon + 1..].trim();
        let value = value
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .or_else(|| {
                value
                    .strip_prefix('\'')
                    .and_then(|rest| rest.strip_suffix('\''))
            })
            .unwrap_or(value)
            .trim();
        if value.is_empty() || value == ">-" || value == ">" || value == "|" {
            return None;
        }
        return Some(value.to_string());
    }
    None
}

/// Falls back to the ID a Backlog.md file name starts with
/// (`hdb-96 - Title.md` -> `hdb-96`) when no frontmatter ID parsed.
fn filename_record_id(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let head = stem.split(" - ").next().unwrap_or(&stem).trim();
    if !head.is_empty()
        && head
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.')
    {
        head.to_string()
    } else {
        stem
    }
}

const PRIVATE_SEGMENTS: [&str; 10] = [
    ".ssh",
    ".gnupg",
    ".aws",
    ".claude",
    ".zcode",
    "secrets",
    "secret",
    "private",
    "credentials",
    ".env",
];

/// Fail-closed private-artifact test by path meaning: name segments
/// and extensions that denote credentials, keys or local secrets
/// classify as private references even when the exact spelling was
/// never enumerated, while lookalikes such as `.env.example`,
/// `keyboard.md` or a public `.pub` key stay source.
fn is_private_path(base_rel: &str) -> bool {
    let segments = path_segments(base_rel);
    let Some(file_name) = segments.last() else {
        return false;
    };
    let lower_segments: Vec<String> = segments.iter().map(|s| s.to_lowercase()).collect();
    let file = file_name.to_lowercase();
    if lower_segments
        .iter()
        .any(|segment| PRIVATE_SEGMENTS.contains(&segment.as_str()))
    {
        return true;
    }
    if lower_segments
        .iter()
        .any(|segment| segment.contains("secret") || segment.contains("credential"))
    {
        return true;
    }
    if file == ".envrc" || (file.starts_with(".env") && file != ".env.example") {
        return true;
    }
    if file.ends_with(".pub") {
        return false;
    }
    let extension = file.rsplit('.').next().unwrap_or("");
    if matches!(
        extension,
        "pem" | "key" | "p12" | "pfx" | "kdbx" | "keystore" | "jks"
    ) {
        return true;
    }
    if matches!(
        file.as_str(),
        "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa"
    ) {
        return true;
    }
    const SUBSTRINGS: [&str; 18] = [
        "secret",
        "credential",
        "password",
        "passwd",
        "private-key",
        "private_key",
        "access-key",
        "access_key",
        "api-key",
        "api_key",
        "apikey",
        "auth-token",
        "access-token",
        "api-token",
        "session-token",
        "service-account",
        "id_rsa",
        "id_ed25519",
    ];
    if SUBSTRINGS.iter().any(|needle| file.contains(needle)) {
        return true;
    }
    let stem_segments: Vec<&str> = file
        .split(|ch: char| ch == '-' || ch == '_' || ch == '.')
        .filter(|part| !part.is_empty())
        .collect();
    stem_segments.iter().any(|part| {
        matches!(
            *part,
            "token"
                | "secret"
                | "secrets"
                | "credential"
                | "credentials"
                | "password"
                | "passwd"
                | "private"
                | "apikey"
                | "key"
        )
    })
}

fn source_reason(kind: ImportElementKind) -> &'static str {
    match kind {
        ImportElementKind::Task => "backlog task record",
        ImportElementKind::Decision => "backlog decision record",
        ImportElementKind::Document => "backlog document record",
        ImportElementKind::Milestone => "backlog milestone record",
        ImportElementKind::Instruction => "agent instruction file",
        ImportElementKind::Skill => "skill file",
        ImportElementKind::Script => "script file (inventoried, never executed)",
        ImportElementKind::File => "project file",
    }
}

const INSTRUCTION_FILE_NAMES: [&str; 6] = [
    "agents.md",
    "agent.md",
    "claude.md",
    "gemini.md",
    "instructions.md",
    "copilot-instructions.md",
];

/// Classifies one file by its path relative to its project base.
/// `backlog_rel` names the backlog folder inside that base (empty
/// when the base is the backlog folder itself, as for workspace
/// records). Returns the kind plus, for documents, the
/// docs-relative path used as a file document's identity.
fn classify_import_kind(
    base_rel: &str,
    backlog_rel: &str,
    executable: bool,
) -> (ImportElementKind, Option<String>) {
    let segments = path_segments(base_rel);
    let lower: Vec<String> = segments.iter().map(|s| s.to_lowercase()).collect();
    let backlog_segments: Vec<String> = path_segments(backlog_rel)
        .iter()
        .map(|s| s.to_lowercase())
        .collect();
    let extension = lower
        .last()
        .and_then(|name| name.rsplit('.').next().filter(|_| name.contains('.')))
        .unwrap_or("");
    let is_markdown = extension == "md";
    if lower.len() >= backlog_segments.len()
        && lower[..backlog_segments.len()] == backlog_segments[..]
    {
        let rest = &lower[backlog_segments.len()..];
        let rest_original = &segments[backlog_segments.len()..];
        let in_dir = |names: &[&str]| -> bool {
            rest.len() > names.len() && names.iter().enumerate().all(|(i, name)| rest[i] == *name)
        };
        if is_markdown {
            if in_dir(&["tasks"])
                || in_dir(&["archive", "tasks"])
                || in_dir(&["drafts"])
                || in_dir(&["archive", "drafts"])
            {
                return (ImportElementKind::Task, None);
            }
            if in_dir(&["decisions"]) || in_dir(&["archive", "decisions"]) {
                return (ImportElementKind::Decision, None);
            }
            if in_dir(&["docs"]) {
                return (
                    ImportElementKind::Document,
                    Some(rest_original[1..].join("/")),
                );
            }
            if in_dir(&["archive", "docs"]) {
                return (
                    ImportElementKind::Document,
                    Some(rest_original[2..].join("/")),
                );
            }
            if in_dir(&["milestones"]) || in_dir(&["archive", "milestones"]) {
                return (ImportElementKind::Milestone, None);
            }
        }
        return (ImportElementKind::File, None);
    }
    if lower.iter().any(|segment| segment == "skills")
        || lower.last().is_some_and(|name| name == "skill.md")
    {
        return (ImportElementKind::Skill, None);
    }
    if lower
        .last()
        .is_some_and(|name| INSTRUCTION_FILE_NAMES.contains(&name.as_str()))
    {
        return (ImportElementKind::Instruction, None);
    }
    if IMPORT_SCRIPT_EXTENSIONS.contains(&extension) || (executable && extension.is_empty()) {
        return (ImportElementKind::Script, None);
    }
    (ImportElementKind::File, None)
}

fn display_join(prefix: &str, rel: &str) -> String {
    if prefix.is_empty() {
        rel.to_string()
    } else if rel.is_empty() {
        prefix.trim_end_matches('/').to_string()
    } else {
        format!("{}/{rel}", prefix.trim_end_matches('/'))
    }
}

/// Walks one tree read-only, appending raw elements. Symlinks are
/// never followed, excluded directories are pruned as one element,
/// and `prune_abs` keeps subtrees owned by another inventory level
/// (workspace records or member projects) out of this walk.
#[allow(clippy::too_many_arguments)]
fn collect_import_tree(
    base: &Path,
    display_prefix: &str,
    backlog_rel: &str,
    origin: &str,
    prune_abs: &[PathBuf],
    out: &mut Vec<RawElement>,
) -> Result<(), ImportPreviewError> {
    let mut stack: Vec<PathBuf> = vec![base.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries: Vec<fs::DirEntry> = fs::read_dir(&dir)
            .map_err(|error| import_io(&dir, &error))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| import_io(&dir, &error))?;
        entries.sort_by_key(|entry| entry.file_name());
        // Visit subdirectories in reverse so files are still
        // processed in name order within each directory; final
        // element order is sorted by path before any report use.
        let mut subdirs: Vec<PathBuf> = Vec::new();
        for entry in &entries {
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|error| import_io(&path, &error))?;
            let base_rel = relative_forward(base, &path);
            let display = display_join(display_prefix, &base_rel);
            if file_type.is_symlink() {
                out.push(RawElement {
                    element: ImportElement {
                        origin: origin.to_string(),
                        kind: ImportElementKind::File,
                        id: display.clone(),
                        path: display,
                        fingerprint: None,
                        assignment: ImportAssignment::Excluded,
                        reason: "symlink: target not followed".to_string(),
                    },
                    base_rel,
                    task: None,
                    decision: None,
                    milestone_title: None,
                    document_rel: None,
                });
                continue;
            }
            if file_type.is_dir() {
                let name = entry.file_name().to_string_lossy().to_lowercase();
                if IMPORT_EXCLUDED_DIRS.contains(&name.as_str()) {
                    out.push(RawElement {
                        element: ImportElement {
                            origin: origin.to_string(),
                            kind: ImportElementKind::File,
                            id: display.clone(),
                            path: display,
                            fingerprint: None,
                            assignment: ImportAssignment::Excluded,
                            reason: format!(
                                "excluded directory: {name} is version-control or generated output, not import source"
                            ),
                        },
                        base_rel,
                        task: None,
                        decision: None,
                        milestone_title: None,
                        document_rel: None,
                    });
                    continue;
                }
                let canonical = fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if prune_abs.contains(&canonical) {
                    continue;
                }
                subdirs.push(path);
                continue;
            }
            if !file_type.is_file() {
                out.push(RawElement {
                    element: ImportElement {
                        origin: origin.to_string(),
                        kind: ImportElementKind::File,
                        id: display.clone(),
                        path: display,
                        fingerprint: None,
                        assignment: ImportAssignment::Excluded,
                        reason: "special file: not regular import source".to_string(),
                    },
                    base_rel,
                    task: None,
                    decision: None,
                    milestone_title: None,
                    document_rel: None,
                });
                continue;
            }
            if base_rel == ".git" {
                out.push(RawElement {
                    element: ImportElement {
                        origin: origin.to_string(),
                        kind: ImportElementKind::File,
                        id: display.clone(),
                        path: display,
                        fingerprint: None,
                        assignment: ImportAssignment::Excluded,
                        reason: "git worktree pointer: not import source".to_string(),
                    },
                    base_rel,
                    task: None,
                    decision: None,
                    milestone_title: None,
                    document_rel: None,
                });
                continue;
            }
            let bytes = fs::read(&path).map_err(|error| import_io(&path, &error))?;
            let fingerprint = crate::locks::sha256_hex(&bytes);
            let executable = {
                #[cfg(unix)]
                {
                    entry
                        .metadata()
                        .map(|meta| meta.mode() & 0o111 != 0)
                        .unwrap_or(false)
                }
                #[cfg(not(unix))]
                {
                    false
                }
            };
            let (kind, document_rel) = classify_import_kind(&base_rel, backlog_rel, executable);
            let private = is_private_path(&base_rel);
            let (assignment, reason) = if private {
                (
                    ImportAssignment::PrivateReference,
                    "private artifact: identified by path and fingerprint only, content not included"
                        .to_string(),
                )
            } else {
                (ImportAssignment::Source, source_reason(kind).to_string())
            };
            let mut task = None;
            let mut decision = None;
            let mut milestone_title = None;
            let content = if assignment == ImportAssignment::Source && kind.is_record() {
                Some(String::from_utf8_lossy(&bytes).into_owned())
            } else {
                None
            };
            let id = match kind {
                ImportElementKind::Task => {
                    let parsed = content
                        .as_deref()
                        .and_then(|text| crate::task::parse_task(text, Some(&path)).ok());
                    let parsed_id = parsed.as_ref().map(|task| task.id.clone());
                    task = parsed;
                    parsed_id
                        .filter(|value| {
                            !value.trim().is_empty() && value.chars().any(|ch| ch.is_ascii_digit())
                        })
                        .or_else(|| {
                            content
                                .as_deref()
                                .and_then(|text| import_frontmatter_scalar(text, "id"))
                        })
                        .unwrap_or_else(|| filename_record_id(&path))
                }
                ImportElementKind::Decision => {
                    let parsed = content
                        .as_deref()
                        .and_then(|text| crate::decisions::parse_decision(text).ok());
                    let parsed_id = parsed.as_ref().map(|decision| decision.id.clone());
                    decision = parsed;
                    parsed_id
                        .filter(|value| {
                            !value.trim().is_empty() && value.chars().any(|ch| ch.is_ascii_digit())
                        })
                        .or_else(|| {
                            content
                                .as_deref()
                                .and_then(|text| import_frontmatter_scalar(text, "id"))
                        })
                        .unwrap_or_else(|| filename_record_id(&path))
                }
                ImportElementKind::Document => content
                    .as_deref()
                    .and_then(|text| import_frontmatter_scalar(text, "id"))
                    .filter(|value| !value.trim().is_empty())
                    .or_else(|| document_rel.clone())
                    .unwrap_or_else(|| display.clone()),
                ImportElementKind::Milestone => {
                    milestone_title = content
                        .as_deref()
                        .and_then(|text| import_frontmatter_scalar(text, "title"));
                    content
                        .as_deref()
                        .and_then(|text| import_frontmatter_scalar(text, "id"))
                        .filter(|value| !value.trim().is_empty())
                        .unwrap_or_else(|| filename_record_id(&path))
                }
                _ => display.clone(),
            };
            out.push(RawElement {
                element: ImportElement {
                    origin: origin.to_string(),
                    kind,
                    id,
                    path: display,
                    fingerprint: Some(fingerprint),
                    assignment,
                    reason,
                },
                base_rel,
                task,
                decision,
                milestone_title,
                document_rel,
            });
        }
        for subdir in subdirs.iter().rev() {
            stack.push(subdir.clone());
        }
    }
    Ok(())
}

fn sort_raw_elements(elements: &mut [RawElement]) {
    elements.sort_by(|left, right| {
        left.element
            .path
            .cmp(&right.element.path)
            .then_with(|| left.element.kind.as_str().cmp(right.element.kind.as_str()))
            .then_with(|| left.element.id.cmp(&right.element.id))
    });
}

fn inventory_fingerprint(revision: &SourceRevision, elements: &[RawElement]) -> String {
    let mut material = format!(
        "commit={}\nbranch={}\ndirty={:?}\n",
        revision.commit.as_deref().unwrap_or("-"),
        revision.branch.as_deref().unwrap_or("-"),
        revision.dirty
    );
    for raw in elements {
        let element = &raw.element;
        material.push_str(&format!(
            "{}|{}|{}|{}|{}|{}\n",
            element.origin,
            element.kind.as_str(),
            element.id,
            element.path,
            element.fingerprint.as_deref().unwrap_or("-"),
            element.assignment.as_str()
        ));
    }
    crate::locks::sha256_hex(material.as_bytes())
}

fn finish_inventory(revision: SourceRevision, mut elements: Vec<RawElement>) -> Inventory {
    sort_raw_elements(&mut elements);
    let fingerprint = inventory_fingerprint(&revision, &elements);
    Inventory {
        revision,
        elements,
        fingerprint,
    }
}

/// Inventories one project tree. A backlog folder outside the
/// project root (only reachable through unusual resolution) is
/// walked separately under its configured name.
fn inventory_project_elements(
    base: &Path,
    display_prefix: &str,
    origin: &str,
    context: &crate::project::ProjectContext,
    out: &mut Vec<RawElement>,
) -> Result<(), ImportPreviewError> {
    match context.backlog_path.strip_prefix(base) {
        Ok(relative) => collect_import_tree(
            base,
            display_prefix,
            &forward_path(relative),
            origin,
            &[],
            out,
        ),
        Err(_) => {
            let backlog_canonical = fs::canonicalize(&context.backlog_path)
                .unwrap_or_else(|_| context.backlog_path.clone());
            collect_import_tree(
                base,
                display_prefix,
                "__outside_backlog__",
                origin,
                &[backlog_canonical.clone()],
                out,
            )?;
            let prefix = format!(
                "{}{}/",
                display_prefix,
                context.backlog_dir_name.trim_end_matches('/')
            );
            collect_import_tree(&context.backlog_path, &prefix, "", origin, &[], out)
        }
    }
}

fn inventory_workspace_elements(
    root: &Path,
    workspace_file: &Path,
    out: &mut Vec<RawElement>,
) -> Result<(), ImportPreviewError> {
    let parsed = read_workspace_file(workspace_file).map_err(ImportPreviewError::InvalidInput)?;
    let records_path = root.join(&parsed.records_directory);
    let mut prune_abs: Vec<PathBuf> = Vec::new();
    if let Ok(canonical) = fs::canonicalize(&records_path) {
        prune_abs.push(canonical);
    }
    for project in &parsed.projects {
        if let Ok(canonical) = fs::canonicalize(&project.path) {
            prune_abs.push(canonical);
        }
    }
    // Root-level files (manifest included) outside the records
    // store and member checkouts, owned by no member inventory.
    collect_import_tree(
        root,
        "",
        &parsed.records_directory,
        "workspace",
        &prune_abs,
        out,
    )?;
    if records_path.is_dir() {
        let prefix = format!("{}/", parsed.records_directory.trim_end_matches('/'));
        collect_import_tree(&records_path, &prefix, "", "workspace", &[], out)?;
    }
    for project in &parsed.projects {
        let origin = project.id.clone();
        if let Some(error) = &project.error {
            out.push(RawElement {
                element: ImportElement {
                    origin: origin.clone(),
                    kind: ImportElementKind::File,
                    id: project.id.clone(),
                    path: project.id.clone(),
                    fingerprint: None,
                    assignment: ImportAssignment::Excluded,
                    reason: format!("workspace project cannot be read: {error}"),
                },
                base_rel: project.id.clone(),
                task: None,
                decision: None,
                milestone_title: None,
                document_rel: None,
            });
            continue;
        }
        match open_project_readonly(&project.path) {
            Ok(context) => {
                let prefix = format!("{}/", project.id);
                inventory_project_elements(&project.path, &prefix, &origin, &context, out)?;
            }
            Err(message) => {
                out.push(RawElement {
                    element: ImportElement {
                        origin: origin.clone(),
                        kind: ImportElementKind::File,
                        id: project.id.clone(),
                        path: project.id.clone(),
                        fingerprint: None,
                        assignment: ImportAssignment::Excluded,
                        reason: format!("workspace project cannot be read: {message}"),
                    },
                    base_rel: project.id.clone(),
                    task: None,
                    decision: None,
                    milestone_title: None,
                    document_rel: None,
                });
            }
        }
    }
    Ok(())
}

fn inventory_root(root: &Path) -> Result<Inventory, ImportPreviewError> {
    if !root.is_dir() {
        return Err(ImportPreviewError::InvalidInput(format!(
            "root does not exist or is not a directory: {}",
            root.display()
        )));
    }
    let canonical = fs::canonicalize(root).map_err(|error| import_io(root, &error))?;
    let workspace_file = workspace_file_at(&canonical).map_err(ImportPreviewError::InvalidInput)?;
    let project = open_project_readonly(&canonical);
    let mut elements: Vec<RawElement> = Vec::new();
    if let Ok(context) = &project {
        inventory_project_elements(&canonical, "", "source", context, &mut elements)?;
    } else if let Some(file) = &workspace_file {
        inventory_workspace_elements(&canonical, file, &mut elements)?;
    } else {
        let detail = project
            .err()
            .unwrap_or_else(|| "no readable backlog configuration".to_string());
        return Err(ImportPreviewError::InvalidInput(format!(
            "{} is neither a backlog project nor a workspace root: {detail}",
            canonical.display()
        )));
    }
    Ok(finish_inventory(source_revision_at(&canonical), elements))
}

/// Inventories a destination tree leniently: a backlog project or
/// workspace when it already is one, otherwise the plain tree as
/// generic files (the shape of a product checkout that has no
/// backlog project yet). An absent destination inventories as an
/// empty, specially fingerprinted tree so creating it later is
/// detected as drift instead of silently matching.
fn inventory_destination(root: &Path) -> Result<Inventory, ImportPreviewError> {
    if !root.exists() {
        return Ok(Inventory {
            revision: SourceRevision {
                commit: None,
                branch: None,
                dirty: None,
            },
            elements: Vec::new(),
            fingerprint: crate::locks::sha256_hex(b"import-preview-absent-destination"),
        });
    }
    if !root.is_dir() {
        return Err(ImportPreviewError::InvalidInput(format!(
            "destination does not exist or is not a directory: {}",
            root.display()
        )));
    }
    let canonical = fs::canonicalize(root).map_err(|error| import_io(root, &error))?;
    let workspace_file = workspace_file_at(&canonical).map_err(ImportPreviewError::InvalidInput)?;
    let project = open_project_readonly(&canonical);
    let mut elements: Vec<RawElement> = Vec::new();
    if let Ok(context) = &project {
        inventory_project_elements(&canonical, "", "source", context, &mut elements)?;
    } else if let Some(file) = &workspace_file {
        inventory_workspace_elements(&canonical, file, &mut elements)?;
    } else {
        collect_import_tree(
            &canonical,
            "",
            "__outside_backlog__",
            "source",
            &[],
            &mut elements,
        )?;
    }
    Ok(finish_inventory(source_revision_at(&canonical), elements))
}

fn preview_fingerprint(source: &Inventory, destination: Option<&Inventory>) -> String {
    let destination_part = destination
        .map(|inventory| inventory.fingerprint.clone())
        .unwrap_or_else(|| "-".to_string());
    crate::locks::sha256_hex(
        format!(
            "schema={}\nsource={}\ndestination={}\n",
            IMPORT_PREVIEW_SCHEMA_VERSION, source.fingerprint, destination_part
        )
        .as_bytes(),
    )
}

fn normalized_id_key(kind: ImportElementKind, id: &str) -> String {
    let trimmed = id.trim();
    if kind == ImportElementKind::Task {
        crate::task::canonical_task_id(trimmed, "task").to_lowercase()
    } else {
        trimmed.to_lowercase()
    }
}

fn task_reference_resolves(target: &str, task_ids: &[String]) -> bool {
    task_ids.iter().any(|candidate| {
        let prefix =
            crate::task::extract_any_prefix(candidate).unwrap_or_else(|| "task".to_string());
        crate::task::task_ids_equal(target, candidate, &prefix)
    })
}

fn milestone_key_of(value: &str) -> String {
    let trimmed = value.trim().to_lowercase();
    let digits = trimmed
        .strip_prefix("m-")
        .filter(|rest| !rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit()))
        .or_else(|| {
            trimmed
                .chars()
                .all(|ch| ch.is_ascii_digit())
                .then_some(trimmed.as_str())
        });
    match digits {
        Some(digits) => {
            let canonical = digits.trim_start_matches('0');
            format!("m-{}", if canonical.is_empty() { "0" } else { canonical })
        }
        None => trimmed,
    }
}

/// Redacts URL userinfo so a credential-bearing reference can enter
/// the report without publishing its secret.
fn redact_url_userinfo(raw: &str) -> String {
    let Some(scheme_end) = raw.find("://") else {
        return raw.to_string();
    };
    let authority_start = scheme_end + 3;
    let authority_end = raw[authority_start..]
        .find('/')
        .map(|index| authority_start + index)
        .unwrap_or(raw.len());
    let authority = &raw[authority_start..authority_end];
    match authority.rfind('@') {
        Some(at) => format!(
            "{}redacted{}",
            &raw[..authority_start],
            &raw[authority_start + at..]
        ),
        None => raw.to_string(),
    }
}

fn is_external_reference(raw: &str) -> bool {
    let lower = raw.to_lowercase();
    raw.contains("://")
        || lower.starts_with("git@")
        || lower.starts_with("hrn:")
        || lower.starts_with("mailto:")
        || lower.starts_with("ssh:")
}

/// Resolves one path-like reference against inventoried relative
/// paths. Returns the displayed target, external flag and verdict.
fn resolve_file_reference(raw: &str, file_paths: &BTreeSet<String>) -> (String, bool, bool) {
    let trimmed = raw.trim();
    if is_external_reference(trimmed) {
        return (redact_url_userinfo(trimmed), true, true);
    }
    if Path::new(trimmed).is_absolute() {
        let base_name = Path::new(trimmed)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "redacted".to_string());
        return (base_name, true, true);
    }
    let normalized = trimmed
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_string();
    // References written against a workspace parent (`../sibling/x`)
    // resolve lexically against a tree root too: try the path with
    // its leading `../` segments stripped, and with the first
    // remaining segment (the sibling tree name) dropped.
    let mut candidates: Vec<String> = vec![normalized.clone()];
    let stripped = normalized.trim_start_matches("../").to_string();
    if stripped != normalized {
        candidates.push(stripped.clone());
        if let Some(slash) = stripped.find('/') {
            candidates.push(stripped[slash + 1..].to_string());
        }
    }
    let resolved = candidates
        .iter()
        .any(|candidate| file_paths.contains(&candidate.to_lowercase()));
    (normalized, false, resolved)
}

fn build_import_links(source: &[RawElement], destination: Option<&Inventory>) -> Vec<ImportLink> {
    let task_ids: Vec<String> = source
        .iter()
        .filter(|raw| raw.element.kind == ImportElementKind::Task)
        .map(|raw| raw.element.id.clone())
        .collect();
    let decision_ids: BTreeSet<String> = source
        .iter()
        .filter(|raw| raw.element.kind == ImportElementKind::Decision)
        .map(|raw| raw.element.id.trim().to_lowercase())
        .collect();
    let mut document_keys: BTreeSet<String> = BTreeSet::new();
    for raw in source
        .iter()
        .filter(|raw| raw.element.kind == ImportElementKind::Document)
    {
        document_keys.insert(raw.element.id.trim().to_lowercase());
        document_keys.insert(raw.element.path.trim().to_lowercase());
        document_keys.insert(raw.base_rel.trim().to_lowercase());
        if let Some(document_rel) = &raw.document_rel {
            document_keys.insert(document_rel.trim().to_lowercase());
        }
    }
    let mut milestone_keys: BTreeSet<String> = BTreeSet::new();
    for raw in source
        .iter()
        .filter(|raw| raw.element.kind == ImportElementKind::Milestone)
    {
        milestone_keys.insert(milestone_key_of(&raw.element.id));
        if let Some(title) = &raw.milestone_title {
            milestone_keys.insert(milestone_key_of(title));
        }
    }
    let mut file_paths: BTreeSet<String> = BTreeSet::new();
    for raw in source {
        file_paths.insert(raw.base_rel.to_lowercase());
        file_paths.insert(raw.element.path.to_lowercase());
    }
    if let Some(destination) = destination {
        for raw in &destination.elements {
            file_paths.insert(raw.base_rel.to_lowercase());
            file_paths.insert(raw.element.path.to_lowercase());
        }
    }
    let mut links: BTreeMap<(String, String, String), ImportLink> = BTreeMap::new();
    let mut push = |from: &RawElement,
                    kind: ImportLinkKind,
                    target: String,
                    external: bool,
                    resolved: bool| {
        let key = (
            from.element.path.clone(),
            kind.as_str().to_string(),
            target.clone(),
        );
        links.entry(key).or_insert_with(|| ImportLink {
            from_id: from.element.id.clone(),
            from_path: from.element.path.clone(),
            kind,
            target,
            external,
            resolved,
        });
    };
    for raw in source {
        if let Some(task) = &raw.task {
            for dependency in &task.dependencies {
                let resolved = task_reference_resolves(dependency, &task_ids);
                push(
                    raw,
                    ImportLinkKind::Dependency,
                    dependency.clone(),
                    false,
                    resolved,
                );
            }
            if let Some(parent) = &task.parent_task_id {
                let resolved = task_reference_resolves(parent, &task_ids);
                push(
                    raw,
                    ImportLinkKind::ParentTask,
                    parent.clone(),
                    false,
                    resolved,
                );
            }
            for subtask in &task.subtasks {
                let resolved = task_reference_resolves(subtask, &task_ids);
                push(
                    raw,
                    ImportLinkKind::Subtask,
                    subtask.clone(),
                    false,
                    resolved,
                );
            }
            for documentation in &task.documentation {
                let normalized = documentation.replace('\\', "/");
                let resolved = document_keys.contains(&normalized.trim().to_lowercase());
                push(
                    raw,
                    ImportLinkKind::Documentation,
                    documentation.clone(),
                    false,
                    resolved,
                );
            }
            if let Some(milestone) = &task.milestone {
                let resolved = milestone_keys.contains(&milestone_key_of(milestone));
                push(
                    raw,
                    ImportLinkKind::Milestone,
                    milestone.clone(),
                    false,
                    resolved,
                );
            }
            for question in &task.questions {
                for decision_id in [&question.decision_id, &question.pending_decision_id]
                    .into_iter()
                    .flatten()
                {
                    let resolved = decision_ids.contains(&decision_id.trim().to_lowercase());
                    push(
                        raw,
                        ImportLinkKind::Decision,
                        decision_id.clone(),
                        false,
                        resolved,
                    );
                }
            }
            for decision_id in task.question_decision_links.values() {
                let resolved = decision_ids.contains(&decision_id.trim().to_lowercase());
                push(
                    raw,
                    ImportLinkKind::Decision,
                    decision_id.clone(),
                    false,
                    resolved,
                );
            }
            for reference in &task.references {
                let (target, external, resolved) = resolve_file_reference(reference, &file_paths);
                let kind = if external {
                    ImportLinkKind::ExternalReference
                } else {
                    ImportLinkKind::FileReference
                };
                push(raw, kind, target, external, resolved);
            }
            for modified in &task.modified_files {
                let (target, external, resolved) = resolve_file_reference(modified, &file_paths);
                let kind = if external {
                    ImportLinkKind::ExternalReference
                } else {
                    ImportLinkKind::ModifiedFile
                };
                push(raw, kind, target, external, resolved);
            }
        }
        if let Some(decision) = &raw.decision {
            if let Some(superseded) = &decision.superseded_by {
                let resolved = decision_ids.contains(&superseded.trim().to_lowercase());
                push(
                    raw,
                    ImportLinkKind::Decision,
                    superseded.clone(),
                    false,
                    resolved,
                );
            }
            if let Some(source_question) = &decision.source_question {
                let resolved = task_reference_resolves(&source_question.task_id, &task_ids);
                push(
                    raw,
                    ImportLinkKind::DecisionSourceTask,
                    source_question.task_id.clone(),
                    false,
                    resolved,
                );
            }
        }
    }
    let mut resolved_links: Vec<ImportLink> = links.into_values().collect();
    resolved_links.sort_by(|left, right| {
        left.from_path
            .cmp(&right.from_path)
            .then_with(|| left.kind.as_str().cmp(right.kind.as_str()))
            .then_with(|| left.target.cmp(&right.target))
            .then_with(|| left.from_id.cmp(&right.from_id))
    });
    resolved_links
}

fn collision_entry(origin: &str, raw: &RawElement) -> ImportCollisionEntry {
    ImportCollisionEntry {
        origin: if origin == "destination" && raw.element.origin == "source" {
            "destination".to_string()
        } else if origin == "destination" {
            format!("destination:{}", raw.element.origin)
        } else {
            raw.element.origin.clone()
        },
        path: raw.element.path.clone(),
        id: raw.element.id.clone(),
        fingerprint: raw.element.fingerprint.clone(),
    }
}

fn build_import_collisions(
    source: &[RawElement],
    destination: Option<&Inventory>,
) -> Vec<ImportCollision> {
    let mut collisions: Vec<ImportCollision> = Vec::new();
    let mut by_id: BTreeMap<(String, String), Vec<&RawElement>> = BTreeMap::new();
    let mut by_fingerprint: BTreeMap<String, Vec<&RawElement>> = BTreeMap::new();
    for raw in source.iter().filter(|raw| {
        raw.element.kind.is_record() && raw.element.assignment == ImportAssignment::Source
    }) {
        let id_key = normalized_id_key(raw.element.kind, &raw.element.id);
        by_id
            .entry((raw.element.kind.as_str().to_string(), id_key))
            .or_default()
            .push(raw);
        if let Some(fingerprint) = &raw.element.fingerprint {
            by_fingerprint
                .entry(fingerprint.clone())
                .or_default()
                .push(raw);
        }
    }
    for ((kind, id_key), group) in &by_id {
        if group.len() > 1 {
            let mut entries: Vec<ImportCollisionEntry> = group
                .iter()
                .map(|raw| collision_entry("source", raw))
                .collect();
            entries.sort_by(|a, b| a.origin.cmp(&b.origin).then_with(|| a.path.cmp(&b.path)));
            collisions.push(ImportCollision {
                kind: ImportCollisionKind::DuplicateId,
                key: format!("{kind}:{id_key}"),
                entries,
            });
        }
    }
    for (fingerprint, group) in &by_fingerprint {
        let distinct_ids: BTreeSet<String> = group
            .iter()
            .map(|raw| normalized_id_key(raw.element.kind, &raw.element.id))
            .collect();
        if group.len() > 1 && distinct_ids.len() > 1 {
            let mut entries: Vec<ImportCollisionEntry> = group
                .iter()
                .map(|raw| collision_entry("source", raw))
                .collect();
            entries.sort_by(|a, b| a.origin.cmp(&b.origin).then_with(|| a.path.cmp(&b.path)));
            collisions.push(ImportCollision {
                kind: ImportCollisionKind::DuplicateFingerprint,
                key: fingerprint.clone(),
                entries,
            });
        }
    }
    if let Some(destination) = destination {
        let mut destination_by_id: BTreeMap<(String, String), Vec<&RawElement>> = BTreeMap::new();
        for raw in destination.elements.iter().filter(|raw| {
            raw.element.kind.is_record() && raw.element.assignment == ImportAssignment::Source
        }) {
            let id_key = normalized_id_key(raw.element.kind, &raw.element.id);
            destination_by_id
                .entry((raw.element.kind.as_str().to_string(), id_key))
                .or_default()
                .push(raw);
        }
        for ((kind, id_key), source_group) in &by_id {
            let Some(destination_group) = destination_by_id.get(&(kind.clone(), id_key.clone()))
            else {
                continue;
            };
            let conflicts = source_group.iter().any(|source_raw| {
                destination_group.iter().any(|destination_raw| {
                    source_raw.element.fingerprint != destination_raw.element.fingerprint
                })
            });
            if conflicts {
                let mut entries: Vec<ImportCollisionEntry> = source_group
                    .iter()
                    .map(|raw| collision_entry("source", raw))
                    .chain(
                        destination_group
                            .iter()
                            .map(|raw| collision_entry("destination", raw)),
                    )
                    .collect();
                entries.sort_by(|a, b| a.origin.cmp(&b.origin).then_with(|| a.path.cmp(&b.path)));
                collisions.push(ImportCollision {
                    kind: ImportCollisionKind::DestinationConflict,
                    key: format!("{kind}:{id_key}"),
                    entries,
                });
            }
        }
    }
    collisions.sort_by(|left, right| {
        left.kind
            .as_str()
            .cmp(right.kind.as_str())
            .then_with(|| left.key.cmp(&right.key))
    });
    collisions
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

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
}
