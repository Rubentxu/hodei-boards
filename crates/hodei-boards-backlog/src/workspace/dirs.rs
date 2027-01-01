//! Per-user base directories, personal descriptors, instance
//! aliases, account preferences, cache clearing and credentials.
//! Nothing personal (absolute checkout paths, account tokens,
//! secrets) is ever written into the project tree.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::discovery::absolute_lexical;
use super::promotion::write_atomic;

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

    /// File holding the personal local catalog (`catalog.toml`): the
    /// rebuildable index from local aliases and managed-project
    /// directory slugs to core registry identities
    /// (`Workspace`/`Project`/`ProjectGroup` HRNs). It lives beside
    /// the other per-user registries in the config home; losing it
    /// loses only the index, never project data, which rebuilds from
    /// the registry records and the real directories under
    /// [`Self::projects_dir`].
    #[must_use]
    pub fn catalog_file(&self) -> Option<PathBuf> {
        self.config_app_dir().map(|dir| dir.join("catalog.toml"))
    }

    /// Directory holding every managed local project root
    /// (`<data>/hodei/boards/projects`), one `<slug>` subdirectory
    /// per project (see [`Self::managed_project_path`]).
    #[must_use]
    pub fn projects_dir(&self) -> Option<PathBuf> {
        self.data_app_dir().map(|dir| dir.join("projects"))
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
        let projects_dir = self.projects_dir().ok_or(DirsError::HomeUnavailable)?;
        Ok(projects_dir.join(slug))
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

    /// Local checkout bindings path for one account:
    /// `instances/<instance>/tenants/<tenant>/checkouts.toml`.
    ///
    /// This machine-local file maps portable repository binding HRNs to
    /// checkout roots. It is separate from the portable repository
    /// bindings so the same workspace resolves to different local paths
    /// on different machines, and it is never exported.
    pub fn checkouts_path(&self, instance: &str, tenant: &str) -> Result<PathBuf, DirsError> {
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
            .join("checkouts.toml"))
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
pub(crate) fn parse_instance_aliases(
    content: &str,
    path: &Path,
) -> Result<InstanceAliases, DirsError> {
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

    /// Stores `secret` under (service, account). The default keeps
    /// a read-only store read-only: an unavailable or read-only
    /// store is a typed refusal, never a plaintext file fallback.
    fn store(
        &self,
        _service: &str,
        _account: &str,
        _label: &str,
        _secret: &str,
    ) -> Result<(), CredentialError> {
        Err(CredentialError::Unavailable(
            "credential store is read-only".to_string(),
        ))
    }

    /// Removes the credential under (service, account). Forgetting
    /// an absent credential is a no-op in the system store.
    fn forget(&self, _service: &str, _account: &str) -> Result<(), CredentialError> {
        Err(CredentialError::Unavailable(
            "credential store is read-only".to_string(),
        ))
    }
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
pub(crate) fn map_secret_tool_output(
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

pub(crate) fn lookup_with_program(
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

fn validate_credential_names(service: &str, account: &str) -> Result<(), CredentialError> {
    if service.is_empty()
        || account.is_empty()
        || service.chars().any(|ch| ch.is_control())
        || account.chars().any(|ch| ch.is_control())
    {
        return Err(CredentialError::Invalid(
            "service and account must be non-empty without control characters".to_string(),
        ));
    }
    Ok(())
}

/// Maps one `secret-tool store`/`clear` outcome. Success is `Ok`;
/// a Secret Service activation failure is `Unavailable`, and any
/// other refusal detail is carried typed (never the secret itself,
/// which only ever travels on stdin).
pub(crate) fn map_secret_tool_write_output(
    success: bool,
    stderr: &str,
) -> Result<(), CredentialError> {
    if success {
        return Ok(());
    }
    let detail = stderr.trim();
    if detail.contains("not activatable")
        || detail.contains("Cannot autolaunch")
        || detail.contains("Failed to connect")
    {
        return Err(CredentialError::Unavailable(detail.to_string()));
    }
    Err(CredentialError::Unavailable(if detail.is_empty() {
        "secret-tool refused the credential write".to_string()
    } else {
        detail.to_string()
    }))
}

pub(crate) fn store_with_program(
    program: &str,
    service: &str,
    account: &str,
    label: &str,
    secret: &str,
) -> Result<(), CredentialError> {
    validate_credential_names(service, account)?;
    if secret.is_empty() {
        return Err(CredentialError::Invalid(
            "credential secret must not be empty".to_string(),
        ));
    }
    let mut child = Command::new(program)
        .args([
            "store",
            &format!("--label={label}"),
            "service",
            service,
            "account",
            account,
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|error| CredentialError::Unavailable(format!("cannot run {program}: {error}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write as _;
        if let Err(error) = stdin.write_all(secret.as_bytes()) {
            drop(stdin);
            let _ = child.wait();
            return Err(CredentialError::Unavailable(format!(
                "cannot write credential to {program}: {error}"
            )));
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|error| CredentialError::Unavailable(format!("cannot run {program}: {error}")))?;
    map_secret_tool_write_output(
        output.status.success(),
        &String::from_utf8_lossy(&output.stderr),
    )
}

pub(crate) fn clear_with_program(
    program: &str,
    service: &str,
    account: &str,
) -> Result<(), CredentialError> {
    validate_credential_names(service, account)?;
    let output = Command::new(program)
        .args(["clear", "service", service, "account", account])
        .output()
        .map_err(|error| CredentialError::Unavailable(format!("cannot run {program}: {error}")))?;
    map_secret_tool_write_output(
        output.status.success(),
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

    fn store(
        &self,
        service: &str,
        account: &str,
        label: &str,
        secret: &str,
    ) -> Result<(), CredentialError> {
        #[cfg(unix)]
        {
            store_with_program("secret-tool", service, account, label, secret)
        }
        #[cfg(not(unix))]
        {
            let _ = (service, account, label, secret);
            Err(CredentialError::Unavailable(
                "no Secret Service backend is wired for this platform".to_string(),
            ))
        }
    }

    fn forget(&self, service: &str, account: &str) -> Result<(), CredentialError> {
        #[cfg(unix)]
        {
            clear_with_program("secret-tool", service, account)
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
