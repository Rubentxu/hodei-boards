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

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::{json, Value};

/// Default server key written into the client configuration.
pub(crate) const DEFAULT_SERVER_NAME: &str = "hodei-boards";

/// Client configuration dialects this generator knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClientKind {
    /// Generic `mcpServers` wrapper (Claude, Cursor and similar).
    Generic,
    /// VS Code wrapper: the top-level key is `servers`.
    VsCode,
}

impl ClientKind {
    fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "generic" | "claude" | "claude-code" | "claude-desktop" | "cursor" | "windsurf"
            | "zed" => Some(Self::Generic),
            "vscode" | "vs-code" | "visual-studio-code" => Some(Self::VsCode),
            _ => None,
        }
    }

    /// Top-level JSON key the server entry lives under.
    fn wrapper_key(self) -> &'static str {
        match self {
            Self::Generic => "mcpServers",
            Self::VsCode => "servers",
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
pub(crate) fn render(request: &ConfigRequest) -> Value {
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
    json!({ request.client.wrapper_key(): { request.server_name.clone(): server } })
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

fn fail(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    ExitCode::FAILURE
}

/// Runs `hodei-boards mcp config [options]`.
///
/// Prints the rendered JSON document to stdout, or writes it to
/// `--output <path>` and keeps stdout empty. Every failure goes to
/// stderr with a non-zero exit and nothing on stdout, so a caller
/// can never mistake a refused configuration for a usable one.
pub(crate) fn run(args: &[String]) -> ExitCode {
    let mut client_value: Option<String> = None;
    let mut name_value: Option<String> = None;
    let mut binary_value: Option<String> = None;
    let mut cwd_value: Option<String> = None;
    let mut workspace_file_value: Option<String> = None;
    let mut workspace_project_value: Option<String> = None;
    let mut output_value: Option<String> = None;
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
    let client = match client_value.as_deref() {
        None => ClientKind::Generic,
        Some(value) => match ClientKind::parse(value) {
            Some(kind) => kind,
            None => {
                return fail(&format!(
                    "unknown client '{value}': use generic, claude, cursor or vscode"
                ));
            }
        },
    };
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
    let document = render(&request);
    let rendered = match serde_json::to_string_pretty(&document) {
        Ok(text) => text,
        Err(error) => return fail(&format!("cannot render configuration: {error}")),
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
