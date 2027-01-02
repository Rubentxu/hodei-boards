//! Per-client MCP stdio configuration generator (HDB-290).
//!
//! Emits the JSON snippet a local MCP client needs to spawn this
//! binary as a stdio server for one explicit project or workspace:
//! an absolute path to the installed binary, the server arguments
//! that pin the target, the process working directory and a minimal
//! environment holding only the pinning variable. Nothing emitted
//! here uses a shell or a relative path, so two configurations for
//! two different projects can never resolve through each other's
//! launch directory or through the client's own working directory.
//!
//! HDB-433 adds reversible in-place application over an existing
//! personal client configuration: detection of the well-known
//! personal profiles (Claude Code, Codex, Qwen, Cursor), a preview
//! with the file hash and a line diff, byte-preserving splicing of
//! only this server entry (other servers, keys and comments stay
//! verbatim), idempotent re-application, undo of only this entry,
//! and rejection of a stale hash so a concurrent edit is never
//! silently overwritten. VS Code user settings live at an
//! OS-specific path, so VS Code stays explicit-path only.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::{json, Value};

/// Default server key written into the client configuration.
pub(crate) const DEFAULT_SERVER_NAME: &str = "hodei-boards";

/// Client configuration dialects this generator knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClientKind {
    /// Generic `mcpServers` wrapper (Claude, Cursor, Qwen and similar).
    Generic,
    /// VS Code wrapper: the top-level key is `servers`.
    VsCode,
    /// Codex TOML configuration: a `[mcp_servers.<name>]` table.
    Toml,
}

impl ClientKind {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "generic" | "claude" | "claude-code" | "claude-desktop" | "cursor" | "windsurf"
            | "zed" | "qwen" | "qwen-code" => Some(Self::Generic),
            "vscode" | "vs-code" | "visual-studio-code" => Some(Self::VsCode),
            "codex" => Some(Self::Toml),
            _ => None,
        }
    }

    /// Top-level JSON key the server entry lives under. Unused for
    /// the TOML dialect beyond naming its document section.
    pub(crate) fn wrapper_key(self) -> &'static str {
        match self {
            Self::Generic => "mcpServers",
            Self::VsCode => "servers",
            Self::Toml => "mcp_servers",
        }
    }
}

/// Explicit target a generated configuration pins the server to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// One Backlog project root, served through `--cwd`.
    Project {
        /// Canonical project root directory.
        root: PathBuf,
    },
    /// A whole workspace manifest, served through `--workspace-file`.
    Workspace {
        /// Canonical workspace manifest path.
        file: PathBuf,
    },
    /// One workspace project by key, through both workspace flags.
    WorkspaceProject {
        /// Canonical workspace manifest path.
        file: PathBuf,
        /// Selected workspace project key.
        key: String,
        /// Canonical root of the selected project checkout.
        project_root: PathBuf,
    },
}

impl Target {
    /// Server arguments pinning this target.
    fn args(&self) -> Vec<String> {
        let mut args = vec!["mcp".to_string(), "start".to_string()];
        match self {
            Self::Project { root } => {
                args.push("--cwd".to_string());
                args.push(root.display().to_string());
            }
            Self::Workspace { file } => {
                args.push("--workspace-file".to_string());
                args.push(file.display().to_string());
            }
            Self::WorkspaceProject { file, key, .. } => {
                args.push("--workspace-file".to_string());
                args.push(file.display().to_string());
                args.push("--workspace-project".to_string());
                args.push(key.clone());
            }
        }
        args
    }

    /// Process working directory for the spawned server.
    fn cwd(&self) -> PathBuf {
        match self {
            Self::Project { root } => root.clone(),
            Self::Workspace { file } => file
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("/")),
            Self::WorkspaceProject { project_root, .. } => project_root.clone(),
        }
    }

    /// Minimal environment: only the pinning variable, never a secret.
    fn env(&self) -> Value {
        match self {
            Self::Project { root } => {
                json!({"BACKLOG_CWD": root.display().to_string()})
            }
            Self::Workspace { file } | Self::WorkspaceProject { file, .. } => {
                json!({"HODEI_BOARDS_WORKSPACE_FILE": file.display().to_string()})
            }
        }
    }
}

/// One validated configuration generation request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConfigRequest {
    /// Absolute path to the installed `hodei-boards` binary.
    pub binary: PathBuf,
    /// Server key inside the client configuration.
    pub server_name: String,
    /// Client dialect to render.
    pub client: ClientKind,
    /// Explicit project or workspace target.
    pub target: Target,
}

/// Renders the client configuration document for a validated request.
///
/// The server entry spawns the binary directly (no shell), pins the
/// target through its arguments and carries only the pinning
/// environment variable.
/// The single server entry every dialect carries: a direct spawn
/// (no shell), the pinning arguments, the working directory and
/// only the pinning environment. It never carries a token, a URL
/// or any other permanent credential.
pub(crate) fn render_entry(request: &ConfigRequest) -> Value {
    let mut server = json!({
        "command": request.binary.display().to_string(),
        "args": request.target.args(),
        "cwd": request.target.cwd().display().to_string(),
        "env": request.target.env(),
    });
    if request.client == ClientKind::VsCode {
        server
            .as_object_mut()
            .expect("server entry is an object")
            .insert("type".to_string(), json!("stdio"));
    }
    server
}

pub(crate) fn render(request: &ConfigRequest) -> Value {
    json!({
        request.client.wrapper_key(): {
            request.server_name.clone(): render_entry(request)
        }
    })
}

/// Escapes a value as a TOML basic string body (no surrounding quotes).
fn toml_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => out.push_str(&format!("\\u{:04X}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out
}

/// The dotted-key segment for a server name in TOML: bare when the
/// name is a valid bare key, quoted otherwise.
fn toml_key_segment(name: &str) -> String {
    if !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        name.to_string()
    } else {
        format!("\"{}\"", toml_escape(name))
    }
}

/// Renders the Codex TOML section for one request: a
/// `[mcp_servers.<name>]` table mirroring the JSON entry fields.
pub(crate) fn render_toml_section(request: &ConfigRequest) -> String {
    let entry = render_entry(request);
    let string_field = |key: &str| -> String {
        entry
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string()
    };
    let args: Vec<String> = entry
        .get("args")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|arg| format!("\"{}\"", toml_escape(arg)))
                .collect()
        })
        .unwrap_or_default();
    let env_pairs: Vec<String> = entry
        .get("env")
        .and_then(Value::as_object)
        .map(|env| {
            env.iter()
                .map(|(key, value)| {
                    let rendered = value.as_str().unwrap_or_default();
                    format!("\"{}\" = \"{}\"", toml_escape(key), toml_escape(rendered))
                })
                .collect()
        })
        .unwrap_or_default();
    format!(
        "[mcp_servers.{}]\ncommand = \"{}\"\nargs = [{}]\ncwd = \"{}\"\nenv = {{ {} }}\n",
        toml_key_segment(&request.server_name),
        toml_escape(&string_field("command")),
        args.join(", "),
        toml_escape(&string_field("cwd")),
        env_pairs.join(", "),
    )
}

/// Resolves a possibly relative path against `current`, lexically
/// normalized, so the emitted configuration never carries an
/// ambiguous relative path.
fn absolute_lexical(current: &Path, value: &str) -> PathBuf {
    let candidate = Path::new(value.trim());
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        current.join(candidate)
    };
    let mut result = PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}

/// Resolves and validates the binary the configuration will spawn.
///
/// An explicit `--binary` may be relative to the caller's directory
/// but is always emitted canonicalized; the default is the running
/// executable, which is the installed binary by construction.
pub(crate) fn resolve_binary(
    explicit: Option<&str>,
    current_dir: &Path,
) -> Result<PathBuf, String> {
    let candidate = match explicit {
        Some(value) if !value.trim().is_empty() => absolute_lexical(current_dir, value),
        _ => std::env::current_exe()
            .map_err(|error| format!("cannot locate this executable: {error}"))?,
    };
    let canonical = std::fs::canonicalize(&candidate).map_err(|error| {
        format!(
            "binary does not exist or is not reachable: {} ({error})",
            candidate.display()
        )
    })?;
    if !canonical.is_file() {
        return Err(format!("binary is not a file: {}", canonical.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&canonical)
            .map_err(|error| format!("cannot inspect binary {}: {error}", canonical.display()))?
            .permissions()
            .mode();
        if mode & 0o111 == 0 {
            return Err(format!("binary is not executable: {}", canonical.display()));
        }
    }
    Ok(canonical)
}

/// Resolves and validates the explicit project for `--cwd`.
///
/// A missing directory fails with the shared runtime-cwd error, a
/// directory without a Backlog project fails clearly, and a
/// subdirectory resolves to its exact project root so the emitted
/// configuration pins that root and nothing above or below it.
pub(crate) fn resolve_project(cwd_option: Option<&str>) -> Result<PathBuf, String> {
    let resolved = hodei_boards_backlog::project::resolve_runtime_cwd(cwd_option)
        .map_err(|error| error.to_string())?;
    let root = hodei_boards_backlog::project::resolve_project_root_for_open(&resolved).map_err(
        |error| match error {
            hodei_boards_backlog::project::ProjectError::NotFound => format!(
                "no Backlog project at or above {}: pass --cwd <project-root>",
                resolved.display()
            ),
            other => other.to_string(),
        },
    )?;
    std::fs::canonicalize(&root)
        .map_err(|error| format!("cannot resolve project {}: {error}", root.display()))
}

/// Resolves and validates an explicit workspace manifest file.
pub(crate) fn resolve_workspace_file(
    explicit: &str,
    current_dir: &Path,
) -> Result<PathBuf, String> {
    let candidate = absolute_lexical(current_dir, explicit);
    let canonical = std::fs::canonicalize(&candidate).map_err(|error| {
        format!(
            "workspace file does not exist: {} ({error})",
            candidate.display()
        )
    })?;
    if !canonical.is_file() {
        return Err(format!(
            "workspace file is not a file: {}",
            canonical.display()
        ));
    }
    // Validate through the shared workspace loader so a malformed
    // manifest is refused at generation time, not at server start.
    hodei_boards_backlog::workspace::read_workspace_projects(&canonical)
        .map_err(|error| format!("invalid workspace file {}: {error}", canonical.display()))?;
    Ok(canonical)
}

/// Resolves one workspace project key to its canonical checkout root.
pub(crate) fn resolve_workspace_project(file: &Path, key: &str) -> Result<PathBuf, String> {
    if key.trim().is_empty() {
        return Err("--workspace-project requires a non-empty key".to_string());
    }
    let project = hodei_boards_backlog::workspace::select_workspace_project(file, key)
        .map_err(|error| error.to_string())?;
    std::fs::canonicalize(&project.path).map_err(|error| {
        format!(
            "workspace project '{key}' path {} is not reachable: {error}",
            project.path.display()
        )
    })
}

/// Validates a server name for the client configuration.
fn validate_server_name(value: &str) -> Result<String, String> {
    let name = value.trim();
    if name.is_empty()
        || name.len() > 64
        || name.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(format!(
            "invalid server name '{value}': use 1-64 visible characters without spaces"
        ));
    }
    Ok(name.to_string())
}

/// One well-known personal client profile candidate (HDB-433).
/// Detection is personal-only by construction: every candidate
/// lives under the user's home or an explicit client config-home
/// environment variable, never inside a project repository, and
/// detection reports existence and path only, never file contents.
pub(crate) struct ProfileCandidate {
    pub(crate) client: &'static str,
    pub(crate) path: Option<PathBuf>,
    pub(crate) dialect: &'static str,
    pub(crate) support: &'static str,
}

/// The personal home directory from the environment, if usable.
fn personal_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// Lists the personal profile candidates this build knows. VS Code
/// user settings have an OS-specific location, so that profile is
/// reported without a path and stays explicit-path only.
pub(crate) fn detect_profiles() -> Vec<ProfileCandidate> {
    let home = personal_home();
    let join = |base: &Path, rest: &str| base.join(rest);
    let from_home = |rest: &str| home.as_ref().map(|dir| join(dir, rest));
    let claude_path = match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir).join(".claude.json")),
        _ => from_home(".claude.json"),
    };
    let codex_path = match std::env::var_os("CODEX_HOME") {
        Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir).join("config.toml")),
        _ => from_home(".codex/config.toml"),
    };
    vec![
        ProfileCandidate {
            client: "claude-code",
            path: claude_path,
            dialect: "json-mcpServers",
            support: "supported",
        },
        ProfileCandidate {
            client: "codex",
            path: codex_path,
            dialect: "toml-mcp_servers",
            support: "supported",
        },
        ProfileCandidate {
            client: "qwen",
            path: from_home(".qwen/settings.json"),
            dialect: "json-mcpServers",
            support: "supported",
        },
        ProfileCandidate {
            client: "cursor",
            path: from_home(".cursor/mcp.json"),
            dialect: "json-mcpServers",
            support: "supported",
        },
        ProfileCandidate {
            client: "vscode",
            path: None,
            dialect: "json-servers",
            support: "explicit-path-only",
        },
    ]
}

/// Normalizes a `--detect --client` filter to profile names, or
/// `None` when the value names no known profile.
fn detect_filter(value: &str) -> Option<Vec<&'static str>> {
    match value.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" | "claude-desktop" => Some(vec!["claude-code"]),
        "codex" => Some(vec!["codex"]),
        "qwen" | "qwen-code" => Some(vec!["qwen"]),
        "cursor" | "windsurf" | "zed" => Some(vec!["cursor"]),
        "vscode" | "vs-code" | "visual-studio-code" => Some(vec!["vscode"]),
        "generic" => Some(vec!["claude-code", "qwen", "cursor"]),
        _ => None,
    }
}

/// Builds the `--detect` JSON document: paths and existence only.
fn detect_document(filter: Option<&str>) -> Value {
    let wanted = filter.and_then(detect_filter);
    let profiles: Vec<Value> = detect_profiles()
        .into_iter()
        .filter(|profile| match &wanted {
            Some(names) => names.contains(&profile.client),
            None => true,
        })
        .map(|profile| {
            json!({
                "client": profile.client,
                "path": profile.path.as_ref().map(|path| path.display().to_string()),
                "exists": profile
                    .path
                    .as_ref()
                    .map(|path| path.is_file())
                    .unwrap_or(false),
                "dialect": profile.dialect,
                "support": profile.support,
            })
        })
        .collect();
    json!({ "profiles": profiles })
}

/// Minimal line diff by common prefix/suffix trimming: exact for
/// the small splices this command makes, and linear on huge files.
fn line_diff(old: &str, new: &str) -> Vec<String> {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut old_end = old_lines.len();
    let mut new_end = new_lines.len();
    while old_end > prefix && new_end > prefix && old_lines[old_end - 1] == new_lines[new_end - 1] {
        old_end -= 1;
        new_end -= 1;
    }
    let mut out = Vec::new();
    for line in &old_lines[prefix..old_end] {
        out.push(format!("-{line}"));
    }
    for line in &new_lines[prefix..new_end] {
        out.push(format!("+{line}"));
    }
    out
}

/// One `"key": value` member of a JSON object, by byte spans.
struct JsonEntry {
    key: String,
    key_start: usize,
    value_start: usize,
    value_end: usize,
}

/// Skips JSON whitespace and `//` / `/* */` comments (JSONC files
/// such as VS Code settings carry comments that must survive).
fn skip_ws_comments(bytes: &[u8], mut index: usize) -> usize {
    loop {
        match bytes.get(index) {
            Some(b' ' | b'\t' | b'\n' | b'\r') => index += 1,
            Some(b'/') if bytes.get(index + 1) == Some(&b'/') => {
                index += 2;
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            Some(b'/') if bytes.get(index + 1) == Some(&b'*') => {
                index += 2;
                while index + 1 < bytes.len() && !(bytes[index] == b'*' && bytes[index + 1] == b'/')
                {
                    index += 1;
                }
                index = (index + 2).min(bytes.len());
            }
            _ => return index,
        }
    }
}

/// Returns the index just past the string starting at `start`.
fn scan_string(bytes: &[u8], start: usize) -> Result<usize, String> {
    let mut index = start + 1;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'"' => return Ok(index + 1),
            _ => index += 1,
        }
    }
    Err("unterminated string in configuration".to_string())
}

/// Returns the index just past the value starting at `start`,
/// scanning nested containers without disturbing their bytes.
fn scan_value(bytes: &[u8], start: usize) -> Result<usize, String> {
    match bytes.get(start) {
        Some(b'"') => scan_string(bytes, start),
        Some(b'{') => scan_container(bytes, start, b'}'),
        Some(b'[') => scan_container(bytes, start, b']'),
        Some(_) => {
            let mut index = start;
            while index < bytes.len()
                && !matches!(
                    bytes[index],
                    b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r'
                )
                && bytes[index] != b'/'
            {
                index += 1;
            }
            if index == start {
                return Err("empty value in configuration".to_string());
            }
            Ok(index)
        }
        None => Err("unexpected end of configuration".to_string()),
    }
}

fn scan_container(bytes: &[u8], start: usize, close: u8) -> Result<usize, String> {
    let mut index = start + 1;
    loop {
        index = skip_ws_comments(bytes, index);
        match bytes.get(index) {
            None => return Err("unterminated container in configuration".to_string()),
            Some(b'"') => index = scan_string(bytes, index)?,
            Some(&c) if c == close => return Ok(index + 1),
            Some(b'{') => index = scan_container(bytes, index, b'}')?,
            Some(b'[') => index = scan_container(bytes, index, b']')?,
            Some(_) => index += 1,
        }
    }
}

/// Parses the members of the object whose `{` is at `open` and
/// returns them with the index of the matching `}`. A trailing
/// comma before `}` is tolerated (JSONC).
fn parse_object_entries(text: &str, open: usize) -> Result<(Vec<JsonEntry>, usize), String> {
    let bytes = text.as_bytes();
    let mut entries = Vec::new();
    let mut index = open + 1;
    loop {
        index = skip_ws_comments(bytes, index);
        match bytes.get(index) {
            None => return Err("unterminated object in configuration".to_string()),
            Some(b'}') => return Ok((entries, index)),
            Some(b',') => index += 1,
            Some(b'"') => {
                let key_start = index;
                let key_end = scan_string(bytes, index)?;
                let key: String = serde_json::from_slice(&bytes[key_start..key_end])
                    .map_err(|error| format!("invalid key in configuration: {error}"))?;
                index = skip_ws_comments(bytes, key_end);
                if bytes.get(index) != Some(&b':') {
                    return Err("expected ':' in configuration object".to_string());
                }
                let value_start = skip_ws_comments(bytes, index + 1);
                let value_end = scan_value(bytes, value_start)?;
                entries.push(JsonEntry {
                    key,
                    key_start,
                    value_start,
                    value_end,
                });
                index = value_end;
            }
            Some(other) => {
                return Err(format!(
                    "unexpected byte '{}' in configuration object",
                    *other as char
                ))
            }
        }
    }
}

/// The indentation (leading whitespace of its line) before `pos`,
/// or the empty string when the line holds other content first.
fn line_indent_before(text: &str, pos: usize) -> String {
    let line_start = text[..pos].rfind('\n').map(|at| at + 1).unwrap_or(0);
    let prefix = &text[line_start..pos];
    if prefix.chars().all(|ch| ch == ' ' || ch == '\t') {
        prefix.to_string()
    } else {
        String::new()
    }
}

/// Pretty-renders an entry value with continuation lines shifted
/// by the member indentation so spliced text stays aligned.
fn pretty_entry_value(entry: &Value, indent: &str) -> String {
    let pretty = serde_json::to_string_pretty(entry).unwrap_or_default();
    let mut out = String::new();
    for (line_index, line) in pretty.lines().enumerate() {
        if line_index > 0 {
            out.push('\n');
            out.push_str(indent);
        }
        out.push_str(line);
    }
    out
}

/// Applies disjoint byte edits from the end of the text backwards.
fn apply_edits(text: &str, edits: &[(usize, usize, String)]) -> String {
    let mut ordered: Vec<&(usize, usize, String)> = edits.iter().collect();
    ordered.sort_by_key(|edit| std::cmp::Reverse(edit.0));
    let mut out = text.to_string();
    for (start, end, replacement) in ordered {
        out.replace_range(*start..*end, replacement);
    }
    out
}

/// Validates that `text` is one object whose `<wrapper>.<name>`
/// member is present exactly when `expect_present` holds.
fn validate_json_shape(
    text: &str,
    wrapper: &str,
    name: &str,
    expect_present: bool,
) -> Result<(), String> {
    let bytes = text.as_bytes();
    let open = skip_ws_comments(bytes, 0);
    if bytes.get(open) != Some(&b'{') {
        return Err("configuration is not a JSON object".to_string());
    }
    let (top, close) = parse_object_entries(text, open)?;
    if skip_ws_comments(bytes, close + 1) != bytes.len() {
        return Err("trailing content after configuration object".to_string());
    }
    let present = top
        .iter()
        .find(|entry| entry.key == wrapper)
        .map(|entry| {
            if bytes.get(entry.value_start) != Some(&b'{') {
                return Err("server wrapper is not an object".to_string());
            }
            parse_object_entries(text, entry.value_start)
                .map(|(inner, _)| inner.iter().any(|member| member.key == name))
        })
        .transpose()?
        .unwrap_or(false);
    if present != expect_present {
        return Err("splice validation failed".to_string());
    }
    Ok(())
}

/// Builds the insertion edit for one new object member, reusing
/// an existing trailing comma when the object carries one.
fn insert_member_edit(
    text: &str,
    entries: &[JsonEntry],
    open: usize,
    member_text: &str,
    indent: &str,
) -> (usize, usize, String) {
    if entries.is_empty() {
        return (open + 1, open + 1, format!("\n{indent}{member_text}"));
    }
    let last = entries.last().expect("non-empty entries");
    let after = skip_ws_comments(text.as_bytes(), last.value_end);
    if text.as_bytes().get(after) == Some(&b',') {
        (after + 1, after + 1, format!("\n{indent}{member_text}"))
    } else {
        (
            last.value_end,
            last.value_end,
            format!(",\n{indent}{member_text}"),
        )
    }
}

/// Member indentation from the first entry, falling back to two
/// spaces when the file is inline or the object is empty.
fn member_indent(text: &str, entries: &[JsonEntry], fallback: String) -> String {
    match entries.first() {
        Some(first) => {
            let indent = line_indent_before(text, first.key_start);
            if indent.is_empty() {
                "  ".to_string()
            } else {
                indent
            }
        }
        None => fallback,
    }
}

/// Splices `entry` under `wrapper.name`, replacing only that
/// member's value when present and inserting it otherwise. Every
/// other byte (other entries, keys and comments) is preserved.
/// Returns `None` when the identical entry is already applied.
fn json_apply(
    text: &str,
    wrapper: &str,
    name: &str,
    entry: &Value,
) -> Result<Option<String>, String> {
    let bytes = text.as_bytes();
    let open = skip_ws_comments(bytes, 0);
    if bytes.get(open) != Some(&b'{') {
        return Err("configuration is not a JSON object; refusing to edit it".to_string());
    }
    let (top, _close) = parse_object_entries(text, open)?;
    let quoted_name = serde_json::to_string(name).unwrap_or_else(|_| format!("\"{name}\""));
    let new_text = if let Some(wrapper_entry) = top.iter().find(|member| member.key == wrapper) {
        if bytes.get(wrapper_entry.value_start) != Some(&b'{') {
            return Err(format!(
                "'{wrapper}' is not an object; refusing to overwrite it"
            ));
        }
        let (inner, _inner_close) = parse_object_entries(text, wrapper_entry.value_start)?;
        let indent = member_indent(
            text,
            &inner,
            format!("{}  ", line_indent_before(text, wrapper_entry.key_start)),
        );
        if let Some(existing) = inner.iter().find(|member| member.key == name) {
            let current: Option<Value> =
                serde_json::from_slice(&bytes[existing.value_start..existing.value_end]).ok();
            if current.as_ref() == Some(entry) {
                return Ok(None);
            }
            let existing_indent = line_indent_before(text, existing.key_start);
            apply_edits(
                text,
                &[(
                    existing.value_start,
                    existing.value_end,
                    pretty_entry_value(entry, &existing_indent),
                )],
            )
        } else {
            let member = format!("{quoted_name}: {}", pretty_entry_value(entry, &indent));
            let edit =
                insert_member_edit(text, &inner, wrapper_entry.value_start, &member, &indent);
            apply_edits(text, &[edit])
        }
    } else {
        let indent = member_indent(text, &top, "  ".to_string());
        let inner_indent = format!("{indent}  ");
        let member = format!(
            "{}: {{\n{inner_indent}{quoted_name}: {}\n{indent}}}",
            serde_json::to_string(wrapper).unwrap_or_else(|_| format!("\"{wrapper}\"")),
            pretty_entry_value(entry, &inner_indent),
        );
        let edit = insert_member_edit(text, &top, open, &member, &indent);
        apply_edits(text, &[edit])
    };
    validate_json_shape(&new_text, wrapper, name, true)?;
    Ok(Some(new_text))
}

/// Removes only the `wrapper.name` member. Returns `None` when the
/// member (or the whole wrapper) is absent, so undo is idempotent.
fn json_undo(text: &str, wrapper: &str, name: &str) -> Result<Option<String>, String> {
    let bytes = text.as_bytes();
    let open = skip_ws_comments(bytes, 0);
    if bytes.get(open) != Some(&b'{') {
        return Err("configuration is not a JSON object; refusing to edit it".to_string());
    }
    let (top, _close) = parse_object_entries(text, open)?;
    let Some(wrapper_entry) = top.iter().find(|member| member.key == wrapper) else {
        return Ok(None);
    };
    if bytes.get(wrapper_entry.value_start) != Some(&b'{') {
        return Err(format!("'{wrapper}' is not an object; refusing to edit it"));
    }
    let (inner, _inner_close) = parse_object_entries(text, wrapper_entry.value_start)?;
    let Some(index) = inner.iter().position(|member| member.key == name) else {
        return Ok(None);
    };
    let existing = &inner[index];
    let mut edits = vec![(existing.key_start, existing.value_end, String::new())];
    let after = skip_ws_comments(bytes, existing.value_end);
    if bytes.get(after) == Some(&b',') {
        edits[0].1 = after + 1;
    } else if index > 0 {
        // Last member without a trailing comma: also drop the
        // separator before it when only whitespace intervenes.
        let mut start = existing.key_start;
        while start > inner[index - 1].value_end
            && matches!(bytes[start - 1], b' ' | b'\t' | b'\n' | b'\r')
        {
            start -= 1;
        }
        if start > 0 && bytes[start - 1] == b',' {
            edits.push((start - 1, start, String::new()));
        }
    }
    let new_text = apply_edits(text, &edits);
    validate_json_shape(&new_text, wrapper, name, false)?;
    Ok(Some(new_text))
}

/// Unescapes a TOML basic-string body (the generated subset plus
/// the standard short escapes and `\u` / `\U` scalar escapes).
fn toml_unescape_basic(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let chars: Vec<char> = body.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        let ch = chars[index];
        index += 1;
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        let escaped = chars.get(index).copied();
        if escaped.is_some() {
            index += 1;
        }
        match escaped {
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some('b') => out.push('\u{8}'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('f') => out.push('\u{c}'),
            Some('r') => out.push('\r'),
            Some(kind @ ('u' | 'U')) => {
                let count = if kind == 'u' { 4 } else { 8 };
                let hex: String = chars.iter().skip(index).take(count).collect();
                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    Some(decoded) => {
                        out.push(decoded);
                        index += hex.chars().count();
                    }
                    None => {
                        out.push('\\');
                        out.push(kind);
                        out.push_str(&hex);
                        index += hex.chars().count();
                    }
                }
            }
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Splits a TOML table-header line into dotted-key segments,
/// unquoting basic (`"`) and literal (`'`) segments. Returns
/// `None` for non-header lines and array-of-tables headers.
fn toml_header_segments(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    if !trimmed.starts_with('[') || trimmed.starts_with("[[") {
        return None;
    }
    let close = trimmed.find(']')?;
    let inner = &trimmed[1..close];
    let chars: Vec<char> = inner.chars().collect();
    let mut segments = Vec::new();
    let mut index = 0usize;
    loop {
        while index < chars.len() && (chars[index] == ' ' || chars[index] == '\t') {
            index += 1;
        }
        if index >= chars.len() {
            break;
        }
        match chars[index] {
            '"' => {
                index += 1;
                let start = index;
                let mut closed = false;
                while index < chars.len() {
                    if chars[index] == '\\' {
                        index += 2;
                        continue;
                    }
                    if chars[index] == '"' {
                        closed = true;
                        break;
                    }
                    index += 1;
                }
                if !closed {
                    return None;
                }
                let body: String = chars[start..index].iter().collect();
                index += 1;
                segments.push(toml_unescape_basic(&body));
            }
            '\'' => {
                index += 1;
                let start = index;
                while index < chars.len() && chars[index] != '\'' {
                    index += 1;
                }
                if index >= chars.len() {
                    return None;
                }
                segments.push(chars[start..index].iter().collect());
                index += 1;
            }
            _ => {
                let start = index;
                while index < chars.len() && chars[index] != '.' {
                    index += 1;
                }
                let body: String = chars[start..index].iter().collect();
                segments.push(body.trim().to_string());
            }
        }
        while index < chars.len() && (chars[index] == ' ' || chars[index] == '\t') {
            index += 1;
        }
        if index >= chars.len() {
            break;
        }
        if chars[index] != '.' {
            return None;
        }
        index += 1;
    }
    Some(segments)
}

/// Byte span of our `[mcp_servers.<name>]` table including any
/// sub-tables (`...env` and similar), up to the next foreign header.
fn toml_ours_span(text: &str, name: &str) -> Option<(usize, usize)> {
    let is_ours = |segments: &[String]| {
        segments.len() >= 2 && segments[0] == "mcp_servers" && segments[1] == name
    };
    let mut first: Option<usize> = None;
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        if let Some(segments) = toml_header_segments(line) {
            if first.is_none() && is_ours(&segments) {
                first = Some(offset);
            } else if first.is_some() && !is_ours(&segments) {
                return first.map(|start| (start, offset));
            }
        }
        offset += line.len();
    }
    first.map(|start| (start, text.len()))
}

fn toml_remove_span(text: &str, span: (usize, usize)) -> String {
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..span.0]);
    out.push_str(&text[span.1..]);
    out
}

/// Appends a section at the end of the document with exactly one
/// blank separator line (or none for an empty document).
fn toml_append_section(base: &str, section: &str) -> String {
    let trimmed = base.trim_end();
    if trimmed.is_empty() {
        section.to_string()
    } else {
        format!("{trimmed}\n\n{section}")
    }
}

/// TOML apply: replaces our table (moving it to the end of the
/// file) or appends it; identical content is a no-op. Returns
/// `None` when the generated section is already present verbatim.
fn toml_apply(text: &str, name: &str, section: &str) -> Option<String> {
    match toml_ours_span(text, name) {
        Some(span) if text[span.0..span.1].trim() == section.trim() => None,
        Some(span) => Some(toml_append_section(&toml_remove_span(text, span), section)),
        None => Some(toml_append_section(text, section)),
    }
}

/// TOML undo: removes our table and its sub-tables only.
fn toml_undo(text: &str, name: &str) -> Option<String> {
    toml_ours_span(text, name).map(|span| toml_remove_span(text, span))
}

/// Computes the in-place result for one request: `Ok(None)` means
/// the file already matches the desired state (idempotent apply or
/// idempotent undo), `Ok(Some(text))` is the spliced document and
/// `Err` refuses the edit without touching the file.
fn compute_in_place(
    text: &str,
    request: &ConfigRequest,
    undo: bool,
) -> Result<Option<String>, String> {
    match request.client {
        ClientKind::Toml => Ok(if undo {
            toml_undo(text, &request.server_name)
        } else {
            toml_apply(text, &request.server_name, &render_toml_section(request))
        }),
        kind => {
            let wrapper = kind.wrapper_key();
            if undo {
                json_undo(text, wrapper, &request.server_name)
            } else {
                json_apply(text, wrapper, &request.server_name, &render_entry(request))
            }
        }
    }
}

/// Runs the `--in-place` modes (HDB-433): preview, apply or undo
/// of the single server entry in an existing personal client
/// configuration file. Refuses paths inside the pinned project or
/// workspace so a client profile can never be written into a
/// repository, and refuses a stale `--if-match-sha256` so a
/// concurrent edit is rejected instead of overwritten.
fn run_in_place(
    request: &ConfigRequest,
    current_dir: &Path,
    in_place: &str,
    preview: bool,
    undo: bool,
    if_match: Option<&str>,
) -> ExitCode {
    let path = absolute_lexical(current_dir, in_place);
    let canonical = match std::fs::canonicalize(&path) {
        Ok(found) => found,
        Err(error) => {
            return fail(&format!(
                "in-place configuration does not exist: {} ({error}); use --output to create a new file",
                path.display()
            ))
        }
    };
    if !canonical.is_file() {
        return fail(&format!(
            "in-place configuration is not a file: {}",
            canonical.display()
        ));
    }
    let boundary = match &request.target {
        Target::Project { root } => root.clone(),
        Target::Workspace { file } | Target::WorkspaceProject { file, .. } => file
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/")),
    };
    if canonical.starts_with(&boundary) {
        return fail(&format!(
            "--in-place refuses to write inside the project repository: {}",
            canonical.display()
        ));
    }
    let text = match std::fs::read_to_string(&canonical) {
        Ok(content) => content,
        Err(error) => return fail(&format!("cannot read {}: {error}", canonical.display())),
    };
    let before_hash = hodei_boards_core::sha256_hex(text.as_bytes());
    if let Some(expected) = if_match {
        let expected = expected.trim().to_ascii_lowercase();
        if expected != before_hash {
            return fail(&format!(
                "configuration changed since preview: expected sha256 {expected}, found {before_hash}; re-run with --preview"
            ));
        }
    }
    let computed = match compute_in_place(&text, request, undo) {
        Ok(value) => value,
        Err(message) => return fail(&message),
    };
    if preview {
        let after_text = computed.as_deref().unwrap_or(text.as_str());
        println!("path: {}", canonical.display());
        println!(
            "action: {}",
            if computed.is_none() {
                "unchanged"
            } else if undo {
                "undo"
            } else {
                "apply"
            }
        );
        println!("sha256-before: {before_hash}");
        println!(
            "sha256-after: {}",
            hodei_boards_core::sha256_hex(after_text.as_bytes())
        );
        if computed.is_some() {
            println!("--- before");
            println!("+++ after");
            for line in line_diff(&text, after_text) {
                println!("{line}");
            }
        }
        return ExitCode::SUCCESS;
    }
    match computed {
        None => {
            eprintln!(
                "unchanged {}: {}",
                canonical.display(),
                if undo {
                    "nothing to undo"
                } else {
                    "entry already applied"
                }
            );
            ExitCode::SUCCESS
        }
        Some(new_text) => match std::fs::write(&canonical, new_text) {
            Ok(()) => {
                eprintln!(
                    "{} {} in {}",
                    if undo { "removed" } else { "applied" },
                    request.server_name,
                    canonical.display()
                );
                ExitCode::SUCCESS
            }
            Err(error) => fail(&format!("cannot write {}: {error}", canonical.display())),
        },
    }
}

fn fail(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    ExitCode::FAILURE
}

/// Runs `hodei-boards mcp config [options]`.
///
/// Prints the rendered document to stdout, or writes it to
/// `--output <path>` and keeps stdout empty. With `--detect` it
/// lists personal client profiles instead of generating anything.
/// With `--in-place <path>` it previews, applies or undoes the
/// single server entry inside an existing personal configuration
/// file (HDB-433). Every failure goes to stderr with a non-zero
/// exit and nothing on stdout, so a caller can never mistake a
/// refused configuration for a usable one.
pub(crate) fn run(args: &[String]) -> ExitCode {
    let mut client_value: Option<String> = None;
    let mut name_value: Option<String> = None;
    let mut binary_value: Option<String> = None;
    let mut cwd_value: Option<String> = None;
    let mut workspace_file_value: Option<String> = None;
    let mut workspace_project_value: Option<String> = None;
    let mut output_value: Option<String> = None;
    let mut in_place_value: Option<String> = None;
    let mut if_match_value: Option<String> = None;
    let mut detect = false;
    let mut preview = false;
    let mut undo = false;
    let mut index = 0usize;
    while index < args.len() {
        let take = |option: &str, index: &mut usize| -> Result<String, ExitCode> {
            *index += 1;
            args.get(*index).cloned().ok_or_else(|| {
                eprintln!("error: {option} requires a value");
                ExitCode::FAILURE
            })
        };
        match args[index].as_str() {
            "-h" | "--help" => {
                print!("{}", crate::cli::MCP_CONFIG_HELP);
                return ExitCode::SUCCESS;
            }
            "--client" => match take("--client", &mut index) {
                Ok(value) => client_value = Some(value),
                Err(code) => return code,
            },
            "--name" => match take("--name", &mut index) {
                Ok(value) => name_value = Some(value),
                Err(code) => return code,
            },
            "--binary" => match take("--binary", &mut index) {
                Ok(value) => binary_value = Some(value),
                Err(code) => return code,
            },
            "--cwd" => match take("--cwd", &mut index) {
                Ok(value) => cwd_value = Some(value),
                Err(code) => return code,
            },
            "--workspace-file" => match take("--workspace-file", &mut index) {
                Ok(value) => workspace_file_value = Some(value),
                Err(code) => return code,
            },
            "--workspace-project" => match take("--workspace-project", &mut index) {
                Ok(value) => workspace_project_value = Some(value),
                Err(code) => return code,
            },
            "--output" => match take("--output", &mut index) {
                Ok(value) => output_value = Some(value),
                Err(code) => return code,
            },
            "--in-place" => match take("--in-place", &mut index) {
                Ok(value) => in_place_value = Some(value),
                Err(code) => return code,
            },
            "--if-match-sha256" => match take("--if-match-sha256", &mut index) {
                Ok(value) => if_match_value = Some(value),
                Err(code) => return code,
            },
            "--detect" => detect = true,
            "--preview" => preview = true,
            "--undo" => undo = true,
            other => return fail(&format!("unknown option '{other}' for 'mcp config'")),
        }
        index += 1;
    }
    if cwd_value.is_some() && workspace_file_value.is_some() {
        return fail(
            "choose one explicit target: --cwd <project-root> or --workspace-file <manifest>, not both",
        );
    }
    if workspace_project_value.is_some() && workspace_file_value.is_none() {
        return fail(
            "--workspace-project requires an explicit --workspace-file <manifest> so the key can never resolve in another workspace",
        );
    }
    if detect
        && (in_place_value.is_some()
            || output_value.is_some()
            || if_match_value.is_some()
            || preview
            || undo)
    {
        return fail(
            "--detect only lists personal profiles; it cannot combine with --in-place, --output, --preview, --undo or --if-match-sha256",
        );
    }
    if (preview || undo || if_match_value.is_some()) && in_place_value.is_none() {
        return fail("--preview, --undo and --if-match-sha256 require --in-place <path>");
    }
    if in_place_value.is_some() && output_value.is_some() {
        return fail(
            "choose one destination: --output <new-file> or --in-place <existing-file>, not both",
        );
    }
    let client = match client_value.as_deref() {
        None => ClientKind::Generic,
        Some(value) => match ClientKind::parse(value) {
            Some(kind) => kind,
            None => {
                return fail(&format!(
                    "unknown client '{value}': use generic, claude, codex, cursor, qwen or vscode"
                ));
            }
        },
    };
    if detect {
        let document = detect_document(client_value.as_deref());
        match serde_json::to_string_pretty(&document) {
            Ok(text) => {
                println!("{text}");
                return ExitCode::SUCCESS;
            }
            Err(error) => return fail(&format!("cannot render detection: {error}")),
        }
    }
    let server_name = match name_value.as_deref() {
        None => DEFAULT_SERVER_NAME.to_string(),
        Some(value) => match validate_server_name(value) {
            Ok(name) => name,
            Err(message) => return fail(&message),
        },
    };
    let current_dir = match std::env::current_dir() {
        Ok(dir) => dir,
        Err(error) => return fail(&format!("cannot read current directory: {error}")),
    };
    let binary = match resolve_binary(binary_value.as_deref(), &current_dir) {
        Ok(path) => path,
        Err(message) => return fail(&message),
    };
    let target = if let Some(file_value) = workspace_file_value.as_deref() {
        let file = match resolve_workspace_file(file_value, &current_dir) {
            Ok(path) => path,
            Err(message) => return fail(&message),
        };
        match workspace_project_value.as_deref() {
            Some(key) => match resolve_workspace_project(&file, key) {
                Ok(project_root) => Target::WorkspaceProject {
                    file,
                    key: key.trim().to_string(),
                    project_root,
                },
                Err(message) => return fail(&message),
            },
            None => Target::Workspace { file },
        }
    } else {
        match resolve_project(cwd_value.as_deref()) {
            Ok(root) => Target::Project { root },
            Err(message) => return fail(&message),
        }
    };
    let request = ConfigRequest {
        binary,
        server_name,
        client,
        target,
    };
    if let Some(in_place) = in_place_value.as_deref() {
        return run_in_place(
            &request,
            &current_dir,
            in_place,
            preview,
            undo,
            if_match_value.as_deref(),
        );
    }
    let rendered = match request.client {
        ClientKind::Toml => render_toml_section(&request).trim_end().to_string(),
        _ => match serde_json::to_string_pretty(&render(&request)) {
            Ok(text) => text,
            Err(error) => return fail(&format!("cannot render configuration: {error}")),
        },
    };
    if let Some(output) = output_value.as_deref() {
        let path = absolute_lexical(&current_dir, output);
        let Some(parent) = path.parent() else {
            return fail(&format!("invalid --output path '{}'", path.display()));
        };
        if !parent.is_dir() {
            return fail(&format!(
                "--output parent directory does not exist: {}",
                parent.display()
            ));
        }
        if let Err(error) = std::fs::write(&path, format!("{rendered}\n")) {
            return fail(&format!("cannot write {}: {error}", path.display()));
        }
        eprintln!("wrote {}", path.display());
        return ExitCode::SUCCESS;
    }
    println!("{rendered}");
    ExitCode::SUCCESS
}
