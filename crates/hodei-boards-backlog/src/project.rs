//! Project root discovery, configuration loading and local project layout.

use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use hodei_boards_core::extension::is_operational_authority_key;
use serde::Serialize;

use crate::config::{parse_config, serialize_config, BacklogConfig, ConfigError, ConfigNumber};

/// File, at a project root or at the enclosing Git top level, that
/// associates the checkout with a Boards instance scope.
///
/// The canonical format is the sectioned form:
///
/// ```text
/// version = 1
/// [board]
/// instance = "hodei.example"
/// tenant = "acme"
/// project = "boards"
/// [repository]
/// name = "org/mono"
/// ```
///
/// Flat `key: value` lines (`instance:`, `tenant:`, `project:`,
/// `source:`, `repository:`) are also accepted, with `:` or `=`
/// separators in any section. `[repository] name` declares a path
/// identity (`org/mono`) that is contrasted with the configured
/// remotes by [`declared_repository_matches`]; a full URL may be
/// declared instead with `repository` or `url`. Unknown keys and
/// unknown sections are ignored so newer files stay readable, but a
/// declared repository identity that matches no remote rejects the
/// whole association (fail closed).
pub const BOARD_ASSOCIATION_FILE: &str = ".board";

/// Environment variable naming a personal (per-user, uncommitted)
/// association file with the same format as [`BOARD_ASSOCIATION_FILE`].
///
/// A personal association takes precedence over the committed `.board`
/// file of the same project when its declared `repository`, when
/// present, matches one of the checkout's Git remotes.
pub const PERSONAL_ASSOCIATION_ENV: &str = "HODEI_BOARDS_ASSOCIATION_FILE";

/// Schema version of the project-resolution explanation document.
pub const EXPLAIN_SCHEMA_VERSION: u32 = 1;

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
    /// More than one incompatible project contains the working directory
    /// and none was explicitly selected, so opening is refused.
    AmbiguousCandidates {
        /// Candidate project roots, nearest first.
        candidates: Vec<String>,
    },
    /// A `.board` or personal association file is malformed.
    InvalidBoardAssociation {
        /// Association file path.
        path: String,
        /// Why the file was rejected.
        message: String,
    },
    /// Configuration parsing failed with a value error.
    Config(ConfigError),
    /// The checkout pinned when a session opened no longer matches
    /// the checkout that the pinned root resolves to now (branch
    /// change, detached HEAD, or a moved worktree).
    CheckoutChanged {
        /// Pinned-versus-current differences, in plain words.
        message: String,
    },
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
            Self::AmbiguousCandidates { candidates } => write!(
                f,
                "Ambiguous project: {} all contain the working directory. Run \x60hodei-boards context explain\x60 to inspect them, then select one explicitly: set BACKLOG_CWD to its root, run from that root, or use --workspace-project <key>.",
                candidates.join(", ")
            ),
            Self::InvalidBoardAssociation { path, message } => {
                write!(f, "Invalid board association in {path}: {message}")
            }
            Self::Config(error) => error.fmt(f),
            Self::CheckoutChanged { message } => write!(
                f,
                "Checkout changed since this session was opened: {message}. Refusing to write; reopen the session in the intended checkout and retry."
            ),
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

/// Git work-tree top level enclosing a directory, when one exists.
#[must_use]
pub fn git_toplevel_at(start_dir: &Path) -> Option<PathBuf> {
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
        None
    } else {
        Some(PathBuf::from(root))
    }
}

/// Runs one Git plumbing command in a directory and returns its
/// trimmed stdout on success.
fn git_output_at(directory: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(directory)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}

fn canonical_or_absolute(base: &Path, value: &str) -> PathBuf {
    let path = Path::new(value);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    fs::canonicalize(&joined).unwrap_or_else(|_| normalize_path(&joined))
}

fn display_path(path: &Path) -> String {
    path.display().to_string()
}

/// Git-resolved identity of one checkout: the clone (common Git
/// directory), the worktree (per-worktree Git directory and top
/// level), and the HEAD attachment (branch ref, or detached).
///
/// Two linked worktrees of one clone share `common_dir` but differ
/// in `git_dir` and `worktree_root`; two clones on the same branch
/// name differ in every directory. The commit SHA is deliberately
/// not part of the identity: committing advances HEAD without
/// changing which checkout a session belongs to (HDB-69).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutIdentity {
    /// Git work-tree top level enclosing the directory.
    pub worktree_root: Option<PathBuf>,
    /// Per-worktree Git directory (`--absolute-git-dir`).
    pub git_dir: Option<PathBuf>,
    /// Clone-wide Git directory shared by linked worktrees.
    pub common_dir: Option<PathBuf>,
    /// Full HEAD ref (`refs/heads/<branch>`) when HEAD is attached.
    pub head_ref: Option<String>,
    /// Short branch name when HEAD is attached to a branch.
    pub branch: Option<String>,
    /// Whether HEAD is detached (no symbolic ref).
    pub detached: bool,
}

impl CheckoutIdentity {
    /// Resolves the checkout identity of a directory through Git, or
    /// `None` when the directory is not inside a Git work tree (or
    /// no longer exists).
    #[must_use]
    pub fn capture_at(directory: &Path) -> Option<Self> {
        let worktree_root = canonical_or_absolute(
            directory,
            &git_output_at(directory, &["rev-parse", "--show-toplevel"])?,
        );
        let git_dir = canonical_or_absolute(
            directory,
            &git_output_at(directory, &["rev-parse", "--absolute-git-dir"])
                .or_else(|| git_output_at(directory, &["rev-parse", "--git-dir"]))?,
        );
        let common_dir = canonical_or_absolute(
            directory,
            &git_output_at(
                directory,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )
            .or_else(|| git_output_at(directory, &["rev-parse", "--git-common-dir"]))?,
        );
        let head_ref = git_output_at(directory, &["symbolic-ref", "-q", "HEAD"]);
        let branch = head_ref
            .as_deref()
            .and_then(|reference| reference.strip_prefix("refs/heads/"))
            .map(str::to_string);
        Some(Self {
            detached: head_ref.is_none(),
            branch,
            head_ref,
            worktree_root: Some(worktree_root),
            git_dir: Some(git_dir),
            common_dir: Some(common_dir),
        })
    }

    /// Revalidates this pinned identity against the checkout that
    /// `directory` resolves to now.
    ///
    /// A moved or removed worktree, a different clone, a branch
    /// change, or a HEAD that became detached (or attached) since
    /// the pin was taken yields [`ProjectError::CheckoutChanged`];
    /// ordinary commits on the same branch pass.
    pub fn ensure_current_at(&self, directory: &Path) -> Result<(), ProjectError> {
        let changed = |message: String| ProjectError::CheckoutChanged { message };
        let Some(current) = Self::capture_at(directory) else {
            return Err(changed(format!(
                "the pinned worktree at {} no longer resolves through Git (it was moved or removed)",
                directory.display()
            )));
        };
        let mut differences: Vec<String> = Vec::new();
        if self.worktree_root != current.worktree_root {
            differences.push(format!(
                "worktree root moved from {} to {}",
                self.worktree_root
                    .as_deref()
                    .map(display_path)
                    .unwrap_or_else(|| "-".to_string()),
                current
                    .worktree_root
                    .as_deref()
                    .map(display_path)
                    .unwrap_or_else(|| "-".to_string())
            ));
        }
        if self.git_dir != current.git_dir {
            differences.push(format!(
                "git directory changed from {} to {}",
                self.git_dir
                    .as_deref()
                    .map(display_path)
                    .unwrap_or_else(|| "-".to_string()),
                current
                    .git_dir
                    .as_deref()
                    .map(display_path)
                    .unwrap_or_else(|| "-".to_string())
            ));
        }
        if self.common_dir != current.common_dir {
            differences.push(format!(
                "clone changed (common Git directory {} -> {})",
                self.common_dir
                    .as_deref()
                    .map(display_path)
                    .unwrap_or_else(|| "-".to_string()),
                current
                    .common_dir
                    .as_deref()
                    .map(display_path)
                    .unwrap_or_else(|| "-".to_string())
            ));
        }
        if self.head_ref != current.head_ref {
            let describe = |identity: &Self| match &identity.branch {
                Some(branch) => format!("branch '{branch}'"),
                None if identity.detached => "a detached HEAD".to_string(),
                None => "HEAD".to_string(),
            };
            differences.push(format!(
                "HEAD changed from {} to {}",
                describe(self),
                describe(&current)
            ));
        }
        if differences.is_empty() {
            Ok(())
        } else {
            Err(changed(differences.join("; ")))
        }
    }
}

/// Resolves the checkout identity of a directory through Git.
///
/// See [`CheckoutIdentity::capture_at`].
#[must_use]
pub fn checkout_identity_at(directory: &Path) -> Option<CheckoutIdentity> {
    CheckoutIdentity::capture_at(directory)
}

/// Finds the enclosing Backlog.md project root starting at a directory.
///
/// Walks ancestors first and falls back to Git's work-tree root so a
/// GIT_WORK_TREE outside the ancestry still resolves like upstream.
///
/// This is the legacy nearest-ancestor lookup. [`ProjectContext::open`]
/// applies the stricter candidate policy of
/// [`resolve_project_root_for_open`].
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
    let root_path = git_toplevel_at(start_dir)?;
    if backlog_context_at(&root_path) {
        Some(root_path)
    } else {
        None
    }
}

/// Every Backlog.md project root enclosing a directory, nearest first.
///
/// Unlike [`find_project_root`], the ancestor walk does not stop at the
/// first hit: in a monorepo an inner project and the project at the
/// repository root can both contain the working directory. Git's
/// work-tree top level is appended last when it is a project outside
/// the ancestry (for example through `GIT_WORK_TREE`).
#[must_use]
pub fn find_project_candidates(start_dir: &Path) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    let mut current = start_dir.to_path_buf();
    loop {
        if backlog_context_at(&current) && !candidates.contains(&current) {
            candidates.push(current.clone());
        }
        let Some(parent) = current.parent().map(Path::to_path_buf) else {
            break;
        };
        if parent == current {
            break;
        }
        current = parent;
    }
    if let Some(root_path) = git_toplevel_at(start_dir) {
        if backlog_context_at(&root_path) && !candidates.contains(&root_path) {
            candidates.push(root_path);
        }
    }
    candidates
}

/// Resolves the one project root an open may use from a directory.
///
/// A single candidate wins. When several incompatible candidates
/// contain the directory, none is guessed: opening is refused with
/// [`ProjectError::AmbiguousCandidates`] unless the directory itself
/// is one candidate root, which counts as explicit selection (the
/// same selection `--workspace-project` performs by pointing
/// `BACKLOG_CWD` at the chosen root).
pub fn resolve_project_root_for_open(start_dir: &Path) -> Result<PathBuf, ProjectError> {
    let candidates = find_project_candidates(start_dir);
    match candidates.as_slice() {
        [] => Err(ProjectError::NotFound),
        [only] => Ok(only.clone()),
        _ => {
            let start = absolute_lexical(start_dir);
            if let Some(selected) = candidates
                .iter()
                .find(|root| absolute_lexical(root) == start)
            {
                return Ok(selected.clone());
            }
            Err(ProjectError::AmbiguousCandidates {
                candidates: candidates
                    .iter()
                    .map(|root| root.display().to_string())
                    .collect(),
            })
        }
    }
}

fn absolute_lexical(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    normalize_path(&joined)
}

/// Where a candidate's instance scope came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AssociationOrigin {
    /// A committed `.board` file associated the checkout.
    BoardFile,
    /// The per-user association named by
    /// [`PERSONAL_ASSOCIATION_ENV`] associated the checkout.
    PersonalAssociation,
    /// A local Git checkout with no applicable association.
    GitLocal,
    /// A filesystem-only Markdown project with no Git repository.
    LocalMarkdown,
}

impl AssociationOrigin {
    /// Stable wire label of the origin.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BoardFile => "board-file",
            Self::PersonalAssociation => "personal-association",
            Self::GitLocal => "git-local",
            Self::LocalMarkdown => "local-markdown",
        }
    }
}

impl fmt::Display for AssociationOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One parsed association file (`.board` or personal association).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardAssociation {
    /// Declared instance, when present.
    pub instance: Option<String>,
    /// Declared tenant account, when present.
    pub tenant: Option<String>,
    /// Declared project identifier, when present.
    pub project: Option<String>,
    /// Declared source identifier, when present.
    pub source: Option<String>,
    /// Declared canonical repository URL, when present.
    pub repository: Option<String>,
    /// File the association was read from.
    pub path: PathBuf,
}

fn valid_scope_token(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| !c.is_whitespace() && !c.is_control() && c != '/' && c != '@')
}

/// Which part of an association file a line belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AssociationSection {
    /// Before any header: flat keys and `version`.
    Root,
    /// `[board]`: instance scope keys.
    Board,
    /// `[repository]`: declared repository identity (`name`/`url`).
    Repository,
    /// Any other `[section]`: parsed for shape, contributes nothing.
    Other,
}

fn association_section(header: &str) -> AssociationSection {
    match header.trim().to_ascii_lowercase().as_str() {
        "board" => AssociationSection::Board,
        "repository" => AssociationSection::Repository,
        _ => AssociationSection::Other,
    }
}

/// Removes a trailing `#` comment that sits outside quotes.
fn strip_association_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    for (index, ch) in line.char_indices() {
        match quote {
            Some(active) if ch == active => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => quote = Some(ch),
            None if ch == '#' => return line[..index].trim_end(),
            None => {}
        }
    }
    line
}

fn unquote_association_value(value: &str) -> &str {
    let trimmed = value.trim();
    if trimmed.len() >= 2
        && ((trimmed.starts_with('"') && trimmed.ends_with('"'))
            || (trimmed.starts_with('\'') && trimmed.ends_with('\'')))
    {
        &trimmed[1..trimmed.len() - 1]
    } else {
        trimmed.trim_matches(|c| c == '\'' || c == '"')
    }
}

fn is_repository_key(key: &str) -> bool {
    matches!(
        key,
        "repository" | "repo" | "remote_url" | "remoteUrl" | "url"
    )
}

/// Parses association content (`.board` or personal association).
///
/// Two spellings are accepted and may be mixed:
///
/// - the sectioned design form, with `[board]` scope keys and a
///   `[repository]` identity (`name = "org/mono"` or `url = "..."`),
///   using `=` or `:` separators and optionally quoted values;
/// - the flat form of `key: value` lines at the root.
///
/// Scope values must be single identity tokens; a declared repository
/// value (URL or path identity such as `org/mono`) must be a single
/// whitespace-free token and is kept verbatim in
/// [`BoardAssociation::repository`]. A `version` other than `1` is
/// rejected instead of being silently misread. Unknown keys and
/// unknown sections are ignored.
pub fn parse_board_association(
    content: &str,
    path: &Path,
) -> Result<BoardAssociation, ProjectError> {
    let invalid = |message: String| ProjectError::InvalidBoardAssociation {
        path: path.display().to_string(),
        message,
    };
    let mut association = BoardAssociation {
        instance: None,
        tenant: None,
        project: None,
        source: None,
        repository: None,
        path: path.to_path_buf(),
    };
    let mut section = AssociationSection::Root;
    for raw_line in content.lines() {
        let line = strip_association_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = association_section(&line[1..line.len() - 1]);
            continue;
        }
        let separator = [line.find('='), line.find(':')].into_iter().flatten().min();
        let Some(separator) = separator else {
            return Err(invalid(format!(
                "expected a `key = value` or `key: value` line, found {line:?}"
            )));
        };
        let raw_key = line[..separator].trim();
        let value = unquote_association_value(&line[separator + 1..]);
        // Dotted TOML keys (`board.instance`, `repository.name`) route
        // like their sectioned spelling.
        let (effective_section, key) = match raw_key.split_once('.') {
            Some((head, tail)) => (association_section(head), tail.trim()),
            None => (section, raw_key),
        };
        // Fail closed on credential-shaped keys (HDB-68/B2), checked
        // before any section is skipped: a versioned or personal
        // descriptor declares scope only, in every section. Secrets
        // placed here would travel with the checkout or sit in a
        // plain file, so the whole association is rejected with the
        // origin named; the credential itself belongs in the system
        // secret store (see workspace::SystemCredentialStore). The
        // classification reuses the core operational-authority
        // policy, which covers compound spellings such as
        // `bearer_token`, `secret_key` and `passwd`.
        if is_operational_authority_key(key) {
            return Err(invalid(format!(
                "credential key {key:?} must not be stored in a descriptor file; credentials come from the system secret store"
            )));
        }
        if effective_section == AssociationSection::Other {
            continue;
        }
        if key == "version" && effective_section == AssociationSection::Root {
            if value != "1" {
                return Err(invalid(format!(
                    "unsupported association version {value:?}: expected 1"
                )));
            }
            continue;
        }
        let is_repository_identity =
            effective_section == AssociationSection::Repository && key == "name";
        let slot = match (effective_section, key) {
            (_, "instance") if effective_section != AssociationSection::Repository => {
                &mut association.instance
            }
            (_, "tenant") | (_, "account")
                if effective_section != AssociationSection::Repository =>
            {
                &mut association.tenant
            }
            (_, "project") | (_, "project_id") | (_, "projectId")
                if effective_section != AssociationSection::Repository =>
            {
                &mut association.project
            }
            (_, "source") | (_, "source_id") | (_, "sourceId")
                if effective_section != AssociationSection::Repository =>
            {
                &mut association.source
            }
            _ if is_repository_identity || is_repository_key(key) => &mut association.repository,
            _ => continue,
        };
        if is_repository_identity || is_repository_key(key) {
            if value.is_empty() || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
                return Err(invalid(format!(
                    "invalid repository value {value:?}: expected a URL or path identity without whitespace"
                )));
            }
        } else if !valid_scope_token(value) {
            return Err(invalid(format!(
                "invalid {key} value {value:?}: expected a single token"
            )));
        }
        *slot = Some(value.to_string());
    }
    Ok(association)
}

fn read_association_file(path: &Path) -> Result<Option<BoardAssociation>, ProjectError> {
    if !path.is_file() {
        return Ok(None);
    }
    let content = fs::read_to_string(path).map_err(|error| io_error(path, error))?;
    Ok(Some(parse_board_association(&content, path)?))
}

/// Soft variant of [`read_association_file`]: a missing file is
/// `(None, None)`; an unreadable or invalid file is
/// `(None, Some(reason))` where the reason names the origin path.
/// Resolution degrades to the next source instead of failing, so an
/// invalid descriptor never displaces a working link (HDB-68).
fn read_association_file_soft(path: &Path) -> (Option<BoardAssociation>, Option<String>) {
    if !path.is_file() {
        return (None, None);
    }
    match fs::read_to_string(path).map_err(|error| io_error(path, error)) {
        Ok(content) => match parse_board_association(&content, path) {
            Ok(association) => (Some(association), None),
            Err(error) => (None, Some(error.to_string())),
        },
        Err(error) => (None, Some(error.to_string())),
    }
}

/// Finds the nearest `.board` for a candidate, searching from its root
/// up to the enclosing Git top level (a monorepo association may live
/// at the repository root while the project sits in a subdirectory).
/// Soft variant: an invalid nearest `.board` yields its rejection
/// reason instead of an error, and no farther file is consulted, so
/// the previous (absent) link is what resolution falls back from.
fn find_board_association_soft(root: &Path) -> (Option<BoardAssociation>, Option<String>) {
    let top = git_toplevel_at(root).filter(|top| root.starts_with(top));
    let mut current = root.to_path_buf();
    loop {
        let (association, rejection) =
            read_association_file_soft(&current.join(BOARD_ASSOCIATION_FILE));
        if association.is_some() || rejection.is_some() {
            return (association, rejection);
        }
        if top.as_deref() == Some(current.as_path()) {
            return (None, None);
        }
        let Some(parent) = current.parent().map(Path::to_path_buf) else {
            return (None, None);
        };
        if parent == current {
            return (None, None);
        }
        current = parent;
        if top.is_none() {
            // Without Git there is no repository boundary to search to:
            // only the project root itself carries an association.
            return (None, None);
        }
    }
}

/// Loads the per-user XDG descriptor for a candidate's committed
/// scope (HDB-68): `instances/<instance>/tenants/<tenant>/<project>.board`
/// below the config app directory, with local alias segments tried
/// after the canonical one. Returns the association, an origin-naming
/// rejection reason, and whether the applied file was this descriptor.
///
/// The lookup is derived from the committed `.board` scope, so two
/// users sharing one committed identity each find only their own
/// descriptor. A descriptor that is invalid, of an unknown version,
/// or declaring a different canonical instance is rejected softly:
/// the committed link applies unchanged.
///
/// Without a valid committed association there is no lookup at all
/// (HDB-68/B1): defaulting the scope to `local`/`local` would let a
/// descriptor planted there invent phantom scope for any
/// unassociated or invalidly associated checkout.
fn load_xdg_personal_descriptor(
    dirs: &crate::workspace::BoardsDirs,
    aliases: &crate::workspace::InstanceAliases,
    committed: Option<&BoardAssociation>,
    project_name: &str,
) -> (Option<BoardAssociation>, Option<String>) {
    let Some(committed) = committed else {
        return (None, None);
    };
    let instance = committed
        .instance
        .clone()
        .unwrap_or_else(|| "local".to_string());
    let tenant = committed
        .tenant
        .clone()
        .unwrap_or_else(|| "local".to_string());
    let project = committed
        .project
        .clone()
        .unwrap_or_else(|| slug_token(project_name));
    let canonical = aliases.canonical_instance(&instance);
    let mut segments = vec![canonical.clone()];
    for alias in aliases.aliases_for(&canonical) {
        if !segments.contains(&alias) {
            segments.push(alias);
        }
    }
    for segment in &segments {
        let Ok(path) = dirs.personal_descriptor_path(segment, &tenant, &project) else {
            // A scope that cannot name a directory (for example an
            // instance token with ':') simply has no XDG descriptor;
            // the committed link is unaffected.
            return (None, None);
        };
        if !path.is_file() {
            continue;
        }
        let (association, rejection) = read_association_file_soft(&path);
        if let Some(reason) = rejection {
            return (
                None,
                Some(format!("personal descriptor rejected: {reason}")),
            );
        }
        // The file can vanish between the existence check above and
        // the read: degrade to an origin-naming rejection instead of
        // panicking, so the committed link below still applies.
        let Some(association) = association else {
            return (
                None,
                Some(format!(
                    "personal descriptor {} could not be read (it may have been removed); the committed link applies unchanged",
                    path.display()
                )),
            );
        };
        if let Some(declared) = &association.instance {
            if aliases.canonical_instance(declared) != canonical {
                return (
                    None,
                    Some(format!(
                        "personal descriptor {} declares instance {declared:?}, which is not the committed instance {instance:?} or one of its aliases; the committed link applies unchanged",
                        path.display()
                    )),
                );
            }
        }
        return (Some(association), None);
    }
    (None, None)
}

fn load_personal_association() -> Result<Option<BoardAssociation>, ProjectError> {
    let Ok(raw) = std::env::var(PERSONAL_ASSOCIATION_ENV) else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let path = absolute_lexical(Path::new(trimmed));
    if !path.is_file() {
        return Err(ProjectError::Io {
            path: path.display().to_string(),
            message: format!(
                "{PERSONAL_ASSOCIATION_ENV} names a personal association file that does not exist"
            ),
        });
    }
    read_association_file(&path)
}

/// Best-effort canonical form of a repository URL for identity
/// comparison: scheme and user dropped, scp-like syntax folded to
/// `host/path`, host lowercased, port and trailing `.git` or `/`
/// removed. This is an identity heuristic, never a security proof.
#[must_use]
pub fn canonical_repository_url(raw: &str) -> String {
    let mut value = raw.trim().to_string();
    while value.ends_with('/') {
        value.pop();
    }
    if let Some(stripped) = value.strip_suffix(".git") {
        value = stripped.trim_end_matches('/').to_string();
    }
    // scp-like syntax: user@host:path (only outside a scheme URL, so a
    // port in ssh://user@host:port/path is not mistaken for the path).
    if let Some(at) = value.find('@') {
        if !value[..at].contains("://") && !value[..at].contains('/') {
            let rest = &value[at + 1..];
            if let Some((host, path)) = rest.split_once(':') {
                value = format!("{host}/{path}");
            }
        }
    }
    if let Some(scheme_end) = value.find("://") {
        value = value[scheme_end + 3..].to_string();
    }
    if let Some(at) = value.find('@') {
        let before = &value[..at];
        if !before.contains('/') {
            value = value[at + 1..].to_string();
        }
    }
    let (host, path) = match value.split_once('/') {
        Some((host, path)) => (host.to_string(), Some(path.to_string())),
        None => (value.clone(), None),
    };
    let host = match host.split_once(':') {
        Some((name, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            name.to_string()
        }
        _ => host,
    };
    let host = host.to_lowercase();
    match path {
        Some(path) => format!("{host}/{path}"),
        None => host,
    }
}

/// One configured Git remote of a checkout.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitRemote {
    /// Remote name (for example `origin`).
    pub name: String,
    /// Configured remote URL as written.
    pub url: String,
}

/// Contrasts a declared repository identity with the configured
/// remotes of a checkout.
///
/// The declared identity is either a full repository URL
/// (`https://github.com/org/mono.git`, `git@github.com:org/mono.git`)
/// or a path identity (`[repository] name = "org/mono"`). Both sides
/// are canonicalized with [`canonical_repository_url`]. A declared
/// identity matches a remote when the canonical forms are equal, or —
/// for path identities containing a `/` — when the canonical remote
/// ends with `/` plus the declared path on a segment boundary (so
/// `org/mono` matches `example.invalid/org/mono` but never
/// `example.invalid/fork/mono`). A single-segment name can only match
/// by exact equality, never by suffix, so it cannot bless a fork
/// under another owner. Returns `false` when there are no remotes:
/// declared identity with nothing to contrast against is a mismatch,
/// never a neutral outcome.
#[must_use]
pub fn declared_repository_matches(declared: &str, remotes: &[GitRemote]) -> bool {
    let declared_canonical = canonical_repository_url(declared);
    remotes.iter().any(|remote| {
        let remote_canonical = canonical_repository_url(&remote.url);
        remote_canonical == declared_canonical
            || (declared_canonical.contains('/')
                && remote_canonical.ends_with(&format!("/{declared_canonical}")))
    })
}

/// Lists the push URL of every configured Git remote of a directory.
#[must_use]
pub fn git_remotes_at(directory: &Path) -> Vec<GitRemote> {
    let output = match Command::new("git")
        .args(["remote", "-v"])
        .current_dir(directory)
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return Vec::new(),
    };
    let mut remotes: Vec<GitRemote> = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut fields = line.split_whitespace();
        let (Some(name), Some(url), Some(kind)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if kind != "(push)" {
            continue;
        }
        let remote = GitRemote {
            name: name.to_string(),
            url: url.to_string(),
        };
        if let Some(existing) = remotes.iter_mut().find(|r| r.name == remote.name) {
            *existing = remote;
        } else {
            remotes.push(remote);
        }
    }
    remotes
}

/// Repository facts explained for one candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryExplanation {
    /// Git work-tree top level, when the candidate lives in a repo.
    pub root: Option<String>,
    /// Configured remotes (push URLs), in `git remote -v` order.
    pub remotes: Vec<GitRemote>,
    /// Repository identity declared by the considered association
    /// (full URL or `[repository] name` path), if any.
    pub declared_repository: Option<String>,
    /// Whether the declared repository matches a configured remote:
    /// `Some(true)`, `Some(false)` for a fork-like mismatch, or `None`
    /// when no repository was declared.
    pub repository_matches: Option<bool>,
}

/// One candidate project explained by [`explain_project_resolution`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectCandidateExplanation {
    /// Candidate project root.
    pub root: String,
    /// Project-relative backlog directory name, when known.
    pub backlog_dir_name: Option<String>,
    /// Configuration file path, when known.
    pub config_path: Option<String>,
    /// Effective backlog destination directory for this candidate
    /// (HDB-69): resolved through Git like the candidate root, so
    /// worktrees of one clone and independent clones on the same
    /// branch name report different destinations.
    pub backlog_path: String,
    /// Git-resolved checkout identity of this candidate (HDB-69):
    /// clone common directory, per-worktree Git directory, and HEAD
    /// attachment. All fields are `None` outside a Git work tree.
    pub checkout: CheckoutIdentity,
    /// Whether this candidate is the selected one.
    pub selected: bool,
    /// Origin of the candidate's effective scope.
    pub origin: AssociationOrigin,
    /// Effective instance scope.
    pub instance: String,
    /// Effective tenant account scope.
    pub tenant: String,
    /// Effective project identifier scope.
    pub project: String,
    /// Effective source identifier scope.
    pub source: String,
    /// Association file that supplied the scope, when one applied.
    pub association_path: Option<String>,
    /// Personal XDG descriptor that applied for this candidate, when
    /// the applied association came from the per-user directory
    /// (HDB-68); its path is the origin of the personal scope.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub personal_descriptor_path: Option<String>,
    /// Personal preferences file of the effective account, when one
    /// exists in the per-user config directory (HDB-68).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub personal_preferences_path: Option<String>,
    /// Whether an association was rejected for this candidate (for
    /// example a fork whose remotes do not match the declared
    /// repository, so it inherits no authorization from it).
    pub association_rejected: bool,
    /// Human-readable rejection reason, when rejected.
    pub rejection_reason: Option<String>,
    /// Repository facts of the candidate.
    pub repository: RepositoryExplanation,
}

/// Explanation of how a directory resolves to a project (HDB-67).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectResolutionExplanation {
    /// Schema version of this document.
    pub schema_version: u32,
    /// Directory resolution started from (absolute, lexical).
    pub start: String,
    /// Origin of the selected candidate, when one is selected.
    pub origin: Option<AssociationOrigin>,
    /// Whether several incompatible candidates contain the start and
    /// none was explicitly selected.
    pub ambiguous: bool,
    /// Selected project root, when one is selected.
    pub selected_root: Option<String>,
    /// Effective instance of the selected candidate.
    pub instance: Option<String>,
    /// Effective tenant account of the selected candidate.
    pub tenant: Option<String>,
    /// Effective project identifier of the selected candidate.
    pub project: Option<String>,
    /// Effective source identifier of the selected candidate.
    pub source: Option<String>,
    /// Every candidate found, nearest first.
    pub candidates: Vec<ProjectCandidateExplanation>,
}

fn slug_token(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-').to_string();
    if cleaned.is_empty()
        || !cleaned
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
    {
        "local".to_string()
    } else {
        cleaned
    }
}

fn candidate_project_name(root: &Path, resolution: &BacklogDirectoryResolution) -> String {
    if let Some(config_path) = &resolution.config_path {
        if let Ok(content) = fs::read_to_string(config_path) {
            if let Ok(document) = parse_config(&content, config_path) {
                let name = document.config.project_name.trim();
                if !name.is_empty() {
                    return name.to_string();
                }
            }
        }
    }
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "local".to_string())
}

fn explain_candidate(
    root: &Path,
    personal: Option<&BoardAssociation>,
    dirs: Option<&crate::workspace::BoardsDirs>,
    aliases: &crate::workspace::InstanceAliases,
    alias_rejection: Option<&str>,
) -> Result<ProjectCandidateExplanation, ProjectError> {
    let resolution = resolve_backlog_directory(root);
    let project_name = candidate_project_name(root, &resolution);
    let git_root = git_toplevel_at(root);
    let checkout_identity = checkout_identity_at(root);
    let remotes = git_remotes_at(root);
    let (board, board_rejection) = find_board_association_soft(root);

    // Rejections accumulate with their origins instead of aborting
    // the explanation (HDB-68): an invalid personal descriptor or
    // alias registry explains itself and the committed link below
    // still applies unchanged.
    let mut rejections: Vec<String> = Vec::new();
    if let Some(reason) = alias_rejection {
        rejections.push(reason.to_string());
    }
    if let Some(reason) = board_rejection {
        rejections.push(format!("board file rejected: {reason}"));
    }
    // The env-named personal association wins when present; the
    // per-user XDG descriptor is consulted only without one.
    let (xdg_personal, xdg_rejection) = match (personal, dirs) {
        (None, Some(resolved)) => {
            load_xdg_personal_descriptor(resolved, aliases, board.as_ref(), &project_name)
        }
        _ => (None, None),
    };
    if let Some(reason) = xdg_rejection {
        rejections.push(reason);
    }

    // The committed `.board` governs the repository binding
    // (HDB-68/B1): when it declares a repository, that declaration
    // is matched against the remotes with independence of any
    // personal descriptor, and a personal descriptor cannot replace
    // it with a different declaration. Personal scope only refines
    // the account fields, inheriting whatever it omits from the
    // committed association instead of falling back to defaults.
    let committed_repository = board.as_ref().and_then(|b| b.repository.clone());
    let committed_matches = committed_repository
        .as_ref()
        .map(|declared| declared_repository_matches(declared, &remotes));

    let mut declared_repository: Option<String> = None;
    let mut repository_matches: Option<bool> = None;
    let mut applied: Option<(AssociationOrigin, &BoardAssociation, bool)> = None;
    for (origin, candidate, is_xdg, is_personal) in [
        (
            AssociationOrigin::PersonalAssociation,
            personal,
            false,
            true,
        ),
        (
            AssociationOrigin::PersonalAssociation,
            xdg_personal.as_ref(),
            true,
            true,
        ),
        (AssociationOrigin::BoardFile, board.as_ref(), false, false),
    ] {
        let Some(association) = candidate else {
            continue;
        };
        if is_personal {
            if let Some(declared) = &committed_repository {
                if committed_matches != Some(true) {
                    rejections.push(format!(
                        "personal descriptor {} cannot override the committed repository binding {declared:?}, which matches no configured remote; a fork does not inherit this association",
                        association.path.display()
                    ));
                    continue;
                }
                if let Some(own) = &association.repository {
                    if canonical_repository_url(own) != canonical_repository_url(declared) {
                        rejections.push(format!(
                            "personal descriptor {} declares repository {own:?} but the committed .board declares {declared:?}; the committed binding governs",
                            association.path.display()
                        ));
                        continue;
                    }
                }
                declared_repository = Some(declared.clone());
                repository_matches = Some(true);
                applied = Some((origin, association, is_xdg));
                break;
            }
        }
        if let Some(declared) = &association.repository {
            // Fail closed (HDB-67/B1): an association that declares a
            // repository identity (full URL or `[repository] name`)
            // only applies when that identity positively matches a
            // configured remote. No remotes, or only fork remotes,
            // means rejection — never scope applied with a null match.
            let matches = declared_repository_matches(declared, &remotes);
            declared_repository = Some(declared.clone());
            repository_matches = Some(matches);
            if !matches {
                rejections.push(format!(
                    "declared repository {declared} matches no configured remote; a fork does not inherit this association"
                ));
                continue;
            }
        } else {
            // No identity declared here: the effective declaration, if
            // this association applies, is this one's (none).
            declared_repository = None;
            repository_matches = None;
        }
        applied = Some((origin, association, is_xdg));
        break;
    }
    debug_assert!(
        declared_repository.is_none() || repository_matches == Some(true) || applied.is_none(),
        "scope must never apply with a declared identity and a null/false match"
    );
    debug_assert!(
        applied.is_none() || repository_matches != Some(false),
        "applied scope must never carry a false repository match"
    );

    let (origin, instance, tenant, project, source, association_path, applied_xdg_path) =
        match applied {
            Some((applied_origin, association, is_xdg)) => {
                // Personal fields refine the committed scope: an
                // omitted field inherits the committed value instead
                // of falling back to a default.
                let pick = |own: &Option<String>, committed: &Option<String>| {
                    own.clone().or_else(|| committed.clone())
                };
                let base_instance = board.as_ref().and_then(|b| b.instance.clone());
                let base_tenant = board.as_ref().and_then(|b| b.tenant.clone());
                let base_project = board.as_ref().and_then(|b| b.project.clone());
                let base_source = board.as_ref().and_then(|b| b.source.clone());
                (
                    applied_origin,
                    pick(&association.instance, &base_instance)
                        .unwrap_or_else(|| "local".to_string()),
                    pick(&association.tenant, &base_tenant).unwrap_or_else(|| "local".to_string()),
                    pick(&association.project, &base_project)
                        .unwrap_or_else(|| slug_token(&project_name)),
                    pick(&association.source, &base_source)
                        .unwrap_or_else(|| slug_token(&project_name)),
                    Some(association.path.display().to_string()),
                    is_xdg.then(|| association.path.display().to_string()),
                )
            }
            None => {
                let origin = if git_root.is_some() {
                    AssociationOrigin::GitLocal
                } else {
                    AssociationOrigin::LocalMarkdown
                };
                let slug = slug_token(&project_name);
                (
                    origin,
                    "local".to_string(),
                    "local".to_string(),
                    slug.clone(),
                    slug,
                    None,
                    None,
                )
            }
        };

    let personal_preferences_path = dirs.and_then(|resolved| {
        resolved
            .personal_preferences_path(&instance, &tenant)
            .ok()
            .filter(|path| path.is_file())
            .map(|path| path.display().to_string())
    });

    let backlog_path = resolution
        .backlog_path
        .clone()
        .unwrap_or_else(|| root.join(resolution.backlog_dir_name.as_deref().unwrap_or("backlog")));
    let checkout = checkout_identity.unwrap_or_else(|| CheckoutIdentity {
        worktree_root: None,
        git_dir: None,
        common_dir: None,
        head_ref: None,
        branch: None,
        detached: false,
    });
    Ok(ProjectCandidateExplanation {
        root: root.display().to_string(),
        backlog_dir_name: resolution.backlog_dir_name.clone(),
        config_path: resolution
            .config_path
            .as_ref()
            .map(|path| path.display().to_string()),
        backlog_path: backlog_path.display().to_string(),
        checkout,
        selected: false,
        origin,
        instance,
        tenant,
        project,
        source,
        association_path,
        personal_descriptor_path: applied_xdg_path,
        personal_preferences_path,
        association_rejected: !rejections.is_empty(),
        rejection_reason: (!rejections.is_empty()).then(|| rejections.join("; ")),
        repository: RepositoryExplanation {
            root: git_root.map(|path| path.display().to_string()),
            remotes,
            declared_repository,
            repository_matches,
        },
    })
}

/// Explains how a directory resolves to a project, without opening it
/// for writing: origin and scope (instance, tenant, project, source)
/// per candidate, plus its repository facts.
///
/// Selection follows [`resolve_project_root_for_open`]: a single
/// candidate, or a start directory that is itself a candidate root,
/// selects that candidate; otherwise the explanation is ambiguous.
pub fn explain_project_resolution(
    start_dir: &Path,
) -> Result<ProjectResolutionExplanation, ProjectError> {
    let dirs = crate::workspace::app_dirs().ok();
    explain_project_resolution_with_dirs(start_dir, dirs.as_ref())
}

/// [`explain_project_resolution`] with explicit per-user directories:
/// `None` disables the XDG personal descriptor, alias registry and
/// preferences lookup (resolution then uses only the env-named
/// personal association and the committed `.board`). An invalid
/// alias registry is reported per candidate as an origin-naming
/// rejection and never blocks the committed link (HDB-68).
pub fn explain_project_resolution_with_dirs(
    start_dir: &Path,
    dirs: Option<&crate::workspace::BoardsDirs>,
) -> Result<ProjectResolutionExplanation, ProjectError> {
    let start = absolute_lexical(start_dir);
    let personal = load_personal_association()?;
    let (aliases, alias_rejection) = match dirs {
        Some(resolved) => match crate::workspace::load_instance_aliases(resolved) {
            Ok(loaded) => (loaded, None),
            Err(error) => (
                crate::workspace::InstanceAliases::default(),
                Some(format!("instance alias registry rejected: {error}")),
            ),
        },
        None => (crate::workspace::InstanceAliases::default(), None),
    };
    let roots = find_project_candidates(&start);
    let mut candidates: Vec<ProjectCandidateExplanation> = Vec::new();
    for root in &roots {
        candidates.push(explain_candidate(
            root,
            personal.as_ref(),
            dirs,
            &aliases,
            alias_rejection.as_deref(),
        )?);
    }
    let selected_index: Option<usize> = if candidates.len() == 1 {
        Some(0)
    } else if candidates
        .iter()
        .any(|candidate| Path::new(&candidate.root) == start.as_path())
    {
        candidates
            .iter()
            .position(|candidate| Path::new(&candidate.root) == start.as_path())
    } else {
        None
    };
    let ambiguous = selected_index.is_none() && !candidates.is_empty();
    if let Some(index) = selected_index {
        candidates[index].selected = true;
    }
    let selected = selected_index.map(|index| &candidates[index]);
    Ok(ProjectResolutionExplanation {
        schema_version: EXPLAIN_SCHEMA_VERSION,
        start: start.display().to_string(),
        origin: selected.map(|candidate| candidate.origin),
        ambiguous,
        selected_root: selected.map(|candidate| candidate.root.clone()),
        instance: selected.map(|candidate| candidate.instance.clone()),
        tenant: selected.map(|candidate| candidate.tenant.clone()),
        project: selected.map(|candidate| candidate.project.clone()),
        source: selected.map(|candidate| candidate.source.clone()),
        candidates,
    })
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
    /// Checkout identity pinned when this session opened the
    /// project (HDB-69), or `None` for filesystem-only projects,
    /// non-Git directories, and synthesized contexts that carry no
    /// pin. Writes through the lock adapters revalidate the pin
    /// before committing; a changed checkout refuses the write
    /// instead of redirecting it to another destination.
    pub checkout: Option<CheckoutIdentity>,
}

impl ProjectContext {
    /// Opens the project enclosing start_dir.
    ///
    /// When several incompatible projects contain the directory, the
    /// open is refused with [`ProjectError::AmbiguousCandidates`]
    /// before anything is read for migration or written, until the
    /// caller selects one root explicitly (see
    /// [`resolve_project_root_for_open`]).
    pub fn open(start_dir: &Path) -> Result<Self, ProjectError> {
        let root = resolve_project_root_for_open(start_dir)?;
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
        // Pin the real clone and worktree this session belongs to;
        // filesystem-only projects carry no Git identity to pin.
        let checkout = if config.filesystem_only == Some(true) {
            None
        } else {
            checkout_identity_at(&root)
        };
        Ok(Self {
            root,
            backlog_dir_name,
            backlog_path,
            config_path,
            config_source,
            config,
            config_written: dirty,
            checkout,
        })
    }

    /// Opens the project selected by the runtime working directory.
    pub fn open_runtime(cwd_option: Option<&str>) -> Result<Self, ProjectError> {
        let cwd = resolve_runtime_cwd(cwd_option)?;
        Self::open(&cwd)
    }

    /// Revalidates the checkout pinned when this session opened
    /// against the checkout its root resolves to now (HDB-69).
    ///
    /// Sessions without a pin (filesystem-only, non-Git, or
    /// synthesized contexts) always pass. A pinned session whose
    /// branch changed, whose HEAD became detached (or attached),
    /// or whose worktree moved is refused with
    /// [`ProjectError::CheckoutChanged`], so a write is never
    /// redirected to a different destination than the pinned one.
    pub fn ensure_checkout_unchanged(&self) -> Result<(), ProjectError> {
        match &self.checkout {
            None => Ok(()),
            Some(pin) => pin.ensure_current_at(&self.root),
        }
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

    #[test]
    fn canonical_repository_url_folds_spellings_of_the_same_remote() {
        let expected = "github.com/org/repo";
        for spelling in [
            "https://github.com/org/repo.git",
            "https://github.com/org/repo/",
            "git@github.com:org/repo.git",
            "ssh://git@github.com/org/repo",
            "ssh://git@github.com:22/org/repo.git",
            "HTTPS://GitHub.COM/org/repo",
        ] {
            assert_eq!(canonical_repository_url(spelling), expected, "{spelling}");
        }
        assert_ne!(
            canonical_repository_url("https://github.com/fork/repo.git"),
            expected
        );
        assert_eq!(
            canonical_repository_url("/srv/repos/org/repo.git"),
            "/srv/repos/org/repo",
        );
    }

    #[test]
    fn board_association_parses_scope_and_rejects_bad_tokens() {
        let path = Path::new(".board");
        let parsed = parse_board_association(
            "# comment\ninstance: hodei.example\ntenant: acme\nproject: boards\nsource: repo-main\nrepository: https://github.com/org/repo.git\nunknown_key: kept-out\n",
            path,
        )
        .expect("parse .board");
        assert_eq!(parsed.instance.as_deref(), Some("hodei.example"));
        assert_eq!(parsed.tenant.as_deref(), Some("acme"));
        assert_eq!(parsed.project.as_deref(), Some("boards"));
        assert_eq!(parsed.source.as_deref(), Some("repo-main"));
        assert_eq!(
            parsed.repository.as_deref(),
            Some("https://github.com/org/repo.git")
        );
        let rejected = parse_board_association("tenant: has space\n", path)
            .expect_err("whitespace token must fail");
        assert!(matches!(
            rejected,
            ProjectError::InvalidBoardAssociation { .. }
        ));
    }

    #[test]
    fn board_association_parses_design_toml_form() {
        let path = Path::new(".board");
        let parsed = parse_board_association(
            "version = 1\n[board]\ninstance = \"hodei.example\"\ntenant = \"acme\"\nproject = \"boards\"\n[repository]\nname = \"org/mono\"\n",
            path,
        )
        .expect("parse design form");
        assert_eq!(parsed.instance.as_deref(), Some("hodei.example"));
        assert_eq!(parsed.tenant.as_deref(), Some("acme"));
        assert_eq!(parsed.project.as_deref(), Some("boards"));
        assert_eq!(parsed.repository.as_deref(), Some("org/mono"));
    }

    #[test]
    fn board_association_parses_sections_with_colon_separators() {
        // The reviewer's probe variant: sections with `:` separators
        // and a `[repository] name`. The declared identity must land
        // in `repository`, never be silently ignored.
        let path = Path::new(".board");
        let parsed = parse_board_association(
            "[board]\ninstance: hodei.example\ntenant: acme\nproject: boards\n[repository]\nname: org/mono\n",
            path,
        )
        .expect("parse colon sections");
        assert_eq!(parsed.instance.as_deref(), Some("hodei.example"));
        assert_eq!(parsed.tenant.as_deref(), Some("acme"));
        assert_eq!(parsed.repository.as_deref(), Some("org/mono"));
        let rejected = parse_board_association("version = 2\n", path)
            .expect_err("unsupported version must fail closed");
        assert!(matches!(
            rejected,
            ProjectError::InvalidBoardAssociation { .. }
        ));
    }

    #[test]
    fn board_association_rejects_credential_keys() {
        let path = Path::new(".board");
        for content in [
            "token = \"s3cr3t\"\n",
            "[board]\ninstance = \"hodei.example\"\npassword = \"s3cr3t\"\n",
            "api_key: s3cr3t\n",
            "client-secret = \"s3cr3t\"\n",
            "bearer_token = \"s3cr3t\"\n",
            "secret_key = \"s3cr3t\"\n",
            "passwd = \"s3cr3t\"\n",
            "[other]\ntoken = \"s3cr3t\"\n",
            "other.secret = \"s3cr3t\"\n",
        ] {
            let rejected = parse_board_association(content, path)
                .expect_err("credential keys must fail closed");
            match &rejected {
                ProjectError::InvalidBoardAssociation { message, .. } => {
                    assert!(
                        message.contains("system secret store"),
                        "reason must name the credential origin: {message}"
                    );
                }
                other => panic!("expected InvalidBoardAssociation, got {other:?}"),
            }
        }
    }

    #[test]
    fn declared_repository_matches_name_against_remotes() {
        let remote = |url: &str| GitRemote {
            name: "origin".to_string(),
            url: url.to_string(),
        };
        // Path identity `org/mono` matches the same repository on any
        // host spelling, and a local path remote ending in org/mono.
        assert!(declared_repository_matches(
            "org/mono",
            &[remote("https://example.invalid/org/mono.git")]
        ));
        assert!(declared_repository_matches(
            "org/mono",
            &[remote("git@example.invalid:org/mono.git")]
        ));
        assert!(declared_repository_matches(
            "org/mono",
            &[remote("/srv/repos/org/mono.git")]
        ));
        // A fork under another owner never matches the path identity.
        assert!(!declared_repository_matches(
            "org/mono",
            &[remote("https://example.invalid/fork/mono.git")]
        ));
        assert!(!declared_repository_matches(
            "org/mono",
            &[remote("https://example.invalid/org/mono-fork.git")]
        ));
        // Full-URL declarations still fold spellings of the same remote.
        assert!(declared_repository_matches(
            "https://example.invalid/org/mono.git",
            &[remote("git@example.invalid:org/mono.git")]
        ));
        // Single-segment names match only by exact equality.
        assert!(!declared_repository_matches(
            "mono",
            &[remote("https://example.invalid/org/mono.git")]
        ));
        // Declared identity with no remotes is a mismatch, not neutral.
        assert!(!declared_repository_matches("org/mono", &[]));
    }

    #[test]
    fn candidates_collect_nested_projects_and_exact_root_selects() {
        let base = std::env::temp_dir().join(format!("hb-candidates-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let outer = base.clone();
        let inner = base.join("pkg/inner");
        let deep = inner.join("deep");
        for root in [&outer, &inner] {
            fs::create_dir_all(root.join("backlog/tasks")).unwrap();
            fs::write(root.join("backlog/config.yml"), "project_name: \"P\"\n").unwrap();
        }
        fs::create_dir_all(&deep).unwrap();
        let candidates = find_project_candidates(&deep);
        assert_eq!(candidates, vec![inner.clone(), outer.clone()]);
        assert_eq!(
            resolve_project_root_for_open(&inner),
            Ok(inner.clone()),
            "the exact root is an explicit selection"
        );
        assert_eq!(resolve_project_root_for_open(&outer), Ok(outer.clone()),);
        let refused = resolve_project_root_for_open(&deep)
            .expect_err("two candidates from a subdir must not be guessed");
        assert!(matches!(refused, ProjectError::AmbiguousCandidates { .. }));
        let explanation = explain_project_resolution(&deep).expect("explain");
        assert!(explanation.ambiguous);
        assert_eq!(explanation.candidates.len(), 2);
        let _ = fs::remove_dir_all(&base);
    }
}
