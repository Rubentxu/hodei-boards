//! Project root discovery, configuration loading and local project layout.
//!
//! Discovery and association validation live in private submodules:
//! `discovery` (ancestor walk and candidate selection),
//! `config_location` (backlog directory and config file resolution),
//! `association` (`.board` parsing and declared-repository rules)
//! and `checkout` (Git identity capture and revalidation). This
//! facade keeps the public API and coordinates them: the project
//! explanation composes discovery, association and checkout facts
//! per candidate without duplicating their rules.

mod association;
mod checkout;
mod config_location;
mod discovery;

#[cfg(test)]
mod tests;

use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::Serialize;

use crate::config::{parse_config, serialize_config, BacklogConfig, ConfigError, ConfigNumber};

use association::{
    find_board_association_soft, load_personal_association, load_xdg_personal_descriptor,
    slug_token,
};

pub use association::{
    canonical_repository_url, declared_repository_matches, parse_board_association,
    AssociationOrigin, BoardAssociation, BOARD_ASSOCIATION_FILE, PERSONAL_ASSOCIATION_ENV,
};
pub use checkout::{
    checkout_identity_at, git_remotes_at, git_toplevel_at, has_git_repository, CheckoutIdentity,
    GitRemote,
};
pub use config_location::{
    normalize_project_backlog_directory, resolve_backlog_directory, BacklogDirectoryResolution,
    ConfigLocation,
};
pub use discovery::{find_project_candidates, find_project_root, resolve_project_root_for_open};

/// Schema version of the project-resolution explanation document.
pub const EXPLAIN_SCHEMA_VERSION: u32 = 1;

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

fn file_exists(path: &Path) -> bool {
    path.is_file()
}

fn directory_exists(path: &Path) -> bool {
    path.is_dir()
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
