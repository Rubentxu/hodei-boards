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

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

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

fn write_atomic(path: &Path, content: &str) -> Result<(), String> {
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
