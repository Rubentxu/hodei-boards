//! Workspace manifest parsing and per-operation project selection.
//!
//! Reading the manifest never creates directories: each entry resolves
//! to an absolute checkout path, entries that cannot be read keep their
//! reason in `error`, and two keys never resolve to the same project
//! data directory. Selection is explicit per operation: the caller
//! passes the manifest and a project key and receives the one checkout
//! that key names. Nothing here mutates a process-wide current project.

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use crate::project::{normalize_project_backlog_directory, resolve_backlog_directory};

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
pub(super) fn node_io_message(operation: &str, path: &Path, error: &std::io::Error) -> String {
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
pub(super) fn resolve_lexical(base: &Path, value: &str) -> PathBuf {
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
pub(super) fn directory_identity(path: &Path) -> Result<String, String> {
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
pub(super) fn parse_quoted(text: &str, start: usize) -> Result<(String, usize), String> {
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
