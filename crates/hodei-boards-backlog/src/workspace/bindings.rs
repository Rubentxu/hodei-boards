//! Portable repository bindings versus local checkout bindings, and
//! root/subdirectory resolution for monorepos, multi-repository projects
//! and projects without code.
//!
//! A [`RepositoryBinding`] (in `hodei-boards-core`) is the portable
//! half: HRN, canonical URL and optional monorepo subdirectory. A
//! [`CheckoutBinding`] is the machine-local half: the checkout root
//! where that repository lives on this machine. This module persists
//! the local checkout bindings in `checkouts.toml` beside the other
//! per-user registries, resolves a portable project against them, and
//! renders a portable export that never carries a local path or a
//! credential.
//!
//! Unbinding only rewrites the local `checkouts.toml` file: the clone
//! directory and its contents are never deleted or modified.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use hodei_boards_core::{
    resolve_project_code_roots, CheckoutBinding, Project, ProjectCodeResolution, RegistryError,
    RepositoryBinding, RepositorySubdirectory, HRN_REPOSITORY_TYPE, HRN_SERVICE,
};
use hodei_hrn::Hrn;
use serde::Serialize;

use super::discovery::resolve_project_root_in_checkout;
use super::{write_atomic, BoardsDirs, DirsError};

/// Schema version of the portable bindings export document.
pub const PORTABLE_BINDINGS_SCHEMA_VERSION: u32 = 1;
/// Header version of the local `checkouts.toml` file.
const CHECKOUTS_VERSION: &str = "1";
/// Maximum stored local path length accepted by the local file format.
const MAX_STORED_PATH_LEN: usize = 4096;

/// Failure of a local checkout-binding operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindingsError {
    /// Per-user directory resolution failed.
    Dirs(DirsError),
    /// A pure registry rule rejected the binding or resolution.
    Core(RegistryError),
    /// Caller input or a persisted checkout record is invalid.
    Invalid(String),
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system error message.
        message: String,
    },
}

impl fmt::Display for BindingsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dirs(error) => error.fmt(formatter),
            Self::Core(error) => error.fmt(formatter),
            Self::Invalid(message) => write!(formatter, "invalid checkout binding: {message}"),
            Self::Io { path, message } => write!(formatter, "cannot access {path}: {message}"),
        }
    }
}

impl std::error::Error for BindingsError {}

impl From<DirsError> for BindingsError {
    fn from(error: DirsError) -> Self {
        Self::Dirs(error)
    }
}

impl From<RegistryError> for BindingsError {
    fn from(error: RegistryError) -> Self {
        Self::Core(error)
    }
}

fn bindings_io(path: &Path, error: std::io::Error) -> BindingsError {
    BindingsError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// Local checkout bindings of one account on one machine.
///
/// Keyed by canonical portable binding HRN; the same portable bindings
/// stored in another `BoardsDirs` (another machine) hold different
/// checkout roots.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckoutBindingFile {
    bindings: BTreeMap<String, CheckoutBinding>,
}

impl CheckoutBindingFile {
    /// An empty checkout-binding set.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// All checkout bindings in canonical binding-HRN order.
    #[must_use]
    pub fn bindings(&self) -> Vec<CheckoutBinding> {
        self.bindings.values().cloned().collect()
    }

    /// The checkout binding for one portable binding HRN, if any.
    #[must_use]
    pub fn for_binding(&self, binding_hrn: &Hrn) -> Option<CheckoutBinding> {
        self.bindings.get(&binding_hrn.canonical()).cloned()
    }

    /// Number of local checkout bindings.
    #[must_use]
    pub fn len(&self) -> usize {
        self.bindings.len()
    }

    /// Whether no local checkout binding is recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }
}

fn field(value: &str, what: &str) -> Result<String, BindingsError> {
    if value.is_empty()
        || value.len() > MAX_STORED_PATH_LEN
        || value.contains('|')
        || value.contains('"')
        || value.contains('\\')
        || value.chars().any(char::is_control)
    {
        return Err(BindingsError::Invalid(format!(
            "{what} cannot be stored in the checkout bindings file"
        )));
    }
    Ok(value.to_string())
}

fn escape_checkout_root(value: &str) -> Result<String, BindingsError> {
    if value.is_empty()
        || value.len() > MAX_STORED_PATH_LEN
        || value.chars().any(char::is_control)
    {
        return Err(BindingsError::Invalid(
            "local checkout root cannot be stored in the checkout bindings file".to_string(),
        ));
    }
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            other => escaped.push(other),
        }
    }
    Ok(escaped)
}

fn render_checkout_bindings(file: &CheckoutBindingFile) -> Result<String, BindingsError> {
    let mut content = format!("version = {CHECKOUTS_VERSION}\n");
    for binding in file.bindings.values() {
        let hrn = field(binding.binding_hrn().canonical().as_str(), "binding HRN")?;
        let root_text = binding
            .checkout_root()
            .to_str()
            .ok_or_else(|| BindingsError::Invalid("checkout root is not UTF-8".to_string()))?;
        let root = escape_checkout_root(root_text)?;
        content.push_str(&format!("checkout = \"{hrn}|{root}\"\n"));
    }
    Ok(content)
}

fn invalid_record(path: &Path, message: String) -> BindingsError {
    BindingsError::Invalid(format!("{}: {message}", path.display()))
}

fn parse_checkout_value(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        let mut value = String::new();
        let mut chars = rest.chars();
        let mut closed = false;
        while let Some(ch) = chars.next() {
            match ch {
                '\\' => match chars.next() {
                    Some('\\') => value.push('\\'),
                    Some('"') => value.push('"'),
                    Some(_) => {
                        return Err("unknown escape in checkout bindings value".to_string());
                    }
                    None => return Err("dangling escape in checkout bindings value".to_string()),
                },
                '"' => {
                    closed = true;
                    break;
                }
                other => value.push(other),
            }
        }
        if !closed {
            return Err("unterminated quoted value in checkout bindings file".to_string());
        }
        let remainder = chars.as_str().trim();
        if !remainder.is_empty() && !remainder.starts_with('#') {
            return Err(
                "unexpected characters after quoted value in checkout bindings file".to_string(),
            );
        }
        Ok(value)
    } else {
        Ok(trimmed
            .trim_matches(|ch| ch == '"' || ch == '\'')
            .to_string())
    }
}

fn parse_checkout_bindings(
    content: &str,
    path: &Path,
    tenant: &str,
) -> Result<CheckoutBindingFile, BindingsError> {
    let mut bindings = BTreeMap::new();
    let mut version_seen = false;
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some(separator) = [line.find('='), line.find(':')].into_iter().flatten().min() else {
            return Err(invalid_record(
                path,
                "expected a `key = value` line".to_string(),
            ));
        };
        let key = line[..separator].trim();
        let value = parse_checkout_value(&line[separator + 1..])
            .map_err(|message| invalid_record(path, message))?;
        match key {
            "version" => {
                if version_seen {
                    return Err(invalid_record(
                        path,
                        "duplicate checkout bindings version".to_string(),
                    ));
                }
                version_seen = true;
                if value != CHECKOUTS_VERSION {
                    return Err(invalid_record(
                        path,
                        "unsupported checkout bindings version".to_string(),
                    ));
                }
            }
            "checkout" => {
                let Some((hrn_part, root_part)) = value.split_once('|') else {
                    return Err(invalid_record(
                        path,
                        "checkout record must have binding-hrn|checkout-root fields".to_string(),
                    ));
                };
                let hrn = Hrn::parse(hrn_part).map_err(|error| {
                    invalid_record(path, format!("malformed repository binding HRN: {error}"))
                })?;
                if hrn.service() != HRN_SERVICE || hrn.resource_type() != HRN_REPOSITORY_TYPE {
                    return Err(invalid_record(
                        path,
                        "checkout record binding HRN is not a Boards repository binding"
                            .to_string(),
                    ));
                }
                if hrn.account() != tenant {
                    return Err(invalid_record(
                        path,
                        "checkout record binding belongs to another account".to_string(),
                    ));
                }
                let checkout = CheckoutBinding::new(hrn.clone(), PathBuf::from(root_part))
                    .map_err(|error| invalid_record(path, error.to_string()))?;
                if bindings.insert(hrn.canonical(), checkout).is_some() {
                    return Err(invalid_record(
                        path,
                        "duplicate checkout record for one repository binding".to_string(),
                    ));
                }
            }
            // Unknown keys are ignored so newer files stay readable.
            _ => {}
        }
    }
    if !version_seen {
        return Err(invalid_record(
            path,
            "missing checkout bindings version header; expected version = 1".to_string(),
        ));
    }
    Ok(CheckoutBindingFile { bindings })
}

/// Loads the local checkout bindings of one account on this machine.
///
/// A missing `checkouts.toml` means no local checkout bindings yet.
pub fn load_checkout_bindings(
    dirs: &BoardsDirs,
    instance: &str,
    tenant: &str,
) -> Result<CheckoutBindingFile, BindingsError> {
    let path = dirs.checkouts_path(instance, tenant)?;
    if !path.is_file() {
        return Ok(CheckoutBindingFile::default());
    }
    let content = fs::read_to_string(&path).map_err(|error| bindings_io(&path, error))?;
    parse_checkout_bindings(&content, &path, tenant)
}

fn save_checkout_bindings(path: &Path, file: &CheckoutBindingFile) -> Result<(), BindingsError> {
    let content = render_checkout_bindings(file)?;
    write_atomic(path, &content).map_err(|message| BindingsError::Io {
        path: path.display().to_string(),
        message,
    })
}

/// Binds a portable repository binding to a local checkout root on this
/// machine.
///
/// Only the local `checkouts.toml` file is written; the checkout
/// directory is never created, moved or modified. Rebinding the same
/// binding HRN updates its local root for this machine. The binding
/// account must match `tenant`, and the root must be an absolute path
/// without `..` segments.
pub fn bind_checkout(
    dirs: &BoardsDirs,
    instance: &str,
    tenant: &str,
    binding: &RepositoryBinding,
    checkout_root: &Path,
) -> Result<CheckoutBinding, BindingsError> {
    if binding.account() != tenant {
        return Err(BindingsError::Invalid(format!(
            "binding account does not match tenant {tenant:?}"
        )));
    }
    let checkout = CheckoutBinding::new(binding.hrn().clone(), checkout_root)?;
    let path = dirs.checkouts_path(instance, tenant)?;
    let mut file = load_checkout_bindings(dirs, instance, tenant)?;
    file.bindings
        .insert(binding.hrn().canonical(), checkout.clone());
    save_checkout_bindings(&path, &file)?;
    Ok(checkout)
}

/// Removes the local checkout binding of `binding_hrn` from this
/// machine and returns it.
///
/// Only `checkouts.toml` is rewritten: the clone directory and every
/// file inside it are preserved exactly, so unbinding never deletes a
/// clone.
pub fn unbind_checkout(
    dirs: &BoardsDirs,
    instance: &str,
    tenant: &str,
    binding_hrn: &Hrn,
) -> Result<CheckoutBinding, BindingsError> {
    if binding_hrn.account() != tenant {
        return Err(BindingsError::Invalid(format!(
            "binding account does not match tenant {tenant:?}"
        )));
    }
    let path = dirs.checkouts_path(instance, tenant)?;
    let mut file = load_checkout_bindings(dirs, instance, tenant)?;
    let removed = file
        .bindings
        .remove(&binding_hrn.canonical())
        .ok_or(RegistryError::RepositoryNotFound)?;
    save_checkout_bindings(&path, &file)?;
    Ok(removed)
}

/// Resolves every portable repository binding of `project` against
/// this machine's local checkout bindings.
///
/// Each bound repository resolves to `checkout_root/subdirectory` and
/// is revalidated against filesystem escapes (including symlinks that
/// leave the checkout root). A binding with no local checkout is
/// reported unbound; a project without repository bindings resolves
/// complete with no roots, so projects without code are first-class.
pub fn resolve_project_checkouts(
    dirs: &BoardsDirs,
    instance: &str,
    tenant: &str,
    project: &Project,
) -> Result<ProjectCodeResolution, BindingsError> {
    if project.account() != tenant {
        return Err(BindingsError::Core(RegistryError::AccountMismatch));
    }
    let file = load_checkout_bindings(dirs, instance, tenant)?;
    let resolution = resolve_project_code_roots(project, &file.bindings())?;
    for root in resolution.roots() {
        let checkout = file
            .for_binding(root.binding_hrn())
            .ok_or(RegistryError::RepositoryNotFound)?;
        let binding = project
            .repositories()
            .iter()
            .find(|binding| binding.hrn() == root.binding_hrn())
            .ok_or(RegistryError::RepositoryNotFound)?;
        resolve_project_root_in_checkout(checkout.checkout_root(), binding.subdirectory())
            .map_err(BindingsError::Invalid)?;
    }
    Ok(resolution)
}

/// One portable repository binding inside the bindings export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableRepositoryBinding {
    /// Canonical repository binding HRN.
    pub binding_hrn: String,
    /// Canonical repository URL with URL userinfo redacted.
    pub canonical_url: String,
    /// Relative project root within a monorepo, when not the repository root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subdirectory: Option<String>,
}

/// One project with its portable repository bindings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableProjectBindings {
    /// Canonical project HRN.
    pub project_hrn: String,
    /// Display name.
    pub name: String,
    /// Stable identifier of the owning task source.
    pub owner_source: String,
    /// Assigned workspace HRN, when one is assigned.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_hrn: Option<String>,
    /// Portable repository bindings in project order; empty for projects
    /// without code.
    pub repositories: Vec<PortableRepositoryBinding>,
}

/// Portable export of repository bindings across projects.
///
/// The document carries only portable repository bindings: it includes
/// no local checkout path and no credential-bearing URL userinfo, so it
/// can move between machines without publishing where a clone lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortableBindingsExport {
    /// Schema version of this export document.
    pub schema_version: u32,
    /// Projects with their portable repository bindings.
    pub projects: Vec<PortableProjectBindings>,
}

/// Builds the portable binding export for `projects`.
///
/// Local checkout bindings are deliberately absent from the output, and
/// every canonical URL is exported with its URL userinfo redacted.
#[must_use]
pub fn export_portable_bindings(projects: &[Project]) -> PortableBindingsExport {
    PortableBindingsExport {
        schema_version: PORTABLE_BINDINGS_SCHEMA_VERSION,
        projects: projects
            .iter()
            .map(|project| PortableProjectBindings {
                project_hrn: project.hrn().canonical(),
                name: project.name().to_string(),
                owner_source: project.owner_source().as_str().to_string(),
                workspace_hrn: project.workspace_hrn().map(Hrn::canonical),
                repositories: project
                    .repositories()
                    .iter()
                    .map(|binding| PortableRepositoryBinding {
                        binding_hrn: binding.hrn().canonical(),
                        canonical_url: binding.canonical_url().redacted(),
                        subdirectory: binding
                            .subdirectory()
                            .map(RepositorySubdirectory::as_str)
                            .map(str::to_string),
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// Renders a portable bindings export as pretty JSON.
pub fn render_portable_bindings_json(
    export: &PortableBindingsExport,
) -> Result<String, BindingsError> {
    serde_json::to_string_pretty(export)
        .map_err(|error| BindingsError::Invalid(format!("cannot render bindings export: {error}")))
}
