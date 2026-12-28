//! Repository discovery, local attachment and selective cloning
//! (HDB-71 / DIST-REG1).
//!
//! This adapter replaces manual `repos.md` bookkeeping: it scans a
//! directory tree for Git checkouts, classifies them against the
//! registered bindings by stable repository identity (the pure rules
//! live in `hodei_boards_core::registry`), records attachments in the
//! per-account local registry file below the CTX2 config directories
//! (`instances/<instance>/tenants/<tenant>/repositories.toml`), and
//! clones one requested repository at a time.
//!
//! Boundaries honored here:
//! - identity is the stable instance/tenant/project/source scope plus
//!   the canonical repository identity, never a directory name;
//! - attaching never duplicates, and detaching only rewrites the
//!   local registry file: checkouts, files and Git data are preserved
//!   byte for byte;
//! - a failed clone leaves the target untouched (the clone runs in a
//!   staging sibling published by rename only on success), so it can
//!   be retried; a non-empty foreign tree is refused, never
//!   overwritten;
//! - cloning one binding downloads only that repository and creates
//!   no Home structure or sibling repository;
//! - no credentials are stored: the registry file rejects
//!   credential-shaped keys, and repository URLs with password
//!   userinfo are rejected on attach, on clone, and at load time
//!   (user-only userinfo without a password is accepted). Error
//!   messages never echo the URL, so a secret cannot leak through
//!   them.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use hodei_boards_core::extension::is_operational_authority_key;
use hodei_boards_core::{
    attach_to_bindings, clone_url, detach_from_bindings, plan_clone, preview_discoveries,
    repository_identity_matches, AttachOutcome, CanonicalLocation, CloneAction, DiscoveryPreview,
    ObservedCheckout, RegistryError, RepositoryBinding, TargetState, HRN_REPOSITORY_TYPE,
    HRN_SERVICE,
};
use hodei_hrn::Hrn;

use crate::project::{git_remotes_at, CheckoutIdentity, GitRemote};
use crate::workspace::{valid_account_segment, write_atomic, BoardsDirs, DirsError};

/// Default scan depth for discovery, relative to the scan root.
pub const DEFAULT_DISCOVER_DEPTH: usize = 2;

/// Failure of repository discovery, attachment, detachment or cloning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoRegistryError {
    /// Base-directory resolution failed.
    Dirs(DirsError),
    /// A pure registry rule rejected the transition.
    Core(RegistryError),
    /// Caller input is invalid (segment, path, record shape, ...).
    Invalid(String),
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system (or storage) message.
        message: String,
    },
    /// The clone target holds a local tree that must not be
    /// overwritten; the tree was left exactly as found.
    RefusedNonEmpty {
        /// Target path that was refused.
        path: String,
    },
    /// The Git clone/resume command failed; the target was left
    /// untouched and the operation can be retried.
    CloneFailed {
        /// Clone URL that was attempted.
        url: String,
        /// Git standard error, trimmed.
        message: String,
    },
}

impl fmt::Display for RepoRegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Dirs(error) => error.fmt(f),
            Self::Core(error) => error.fmt(f),
            Self::Invalid(message) => write!(f, "invalid repository registry input: {message}"),
            Self::Io { path, message } => write!(f, "cannot access {path}: {message}"),
            Self::RefusedNonEmpty { path } => write!(
                f,
                "refusing to overwrite the non-empty local tree at {path}; move it aside or pick another target"
            ),
            Self::CloneFailed { url, message } => {
                write!(f, "cloning {url} failed: {message}")
            }
        }
    }
}

impl std::error::Error for RepoRegistryError {}

impl From<DirsError> for RepoRegistryError {
    fn from(error: DirsError) -> Self {
        Self::Dirs(error)
    }
}

impl From<RegistryError> for RepoRegistryError {
    fn from(error: RegistryError) -> Self {
        Self::Core(error)
    }
}

fn io_error(path: &Path, message: String) -> RepoRegistryError {
    RepoRegistryError::Io {
        path: path.display().to_string(),
        message,
    }
}

/// One locally attached repository binding.
///
/// `project_hrn` and `binding_hrn` are canonical HRNs; together with
/// the instance/tenant folder of the registry file they compose the
/// stable identity. `local_path` is the discovered or cloned checkout
/// location when the adapter knows one; identity never depends on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryRecord {
    /// Canonical HRN of the project the binding belongs to.
    pub project_hrn: String,
    /// Canonical HRN of the repository binding.
    pub binding_hrn: String,
    /// Canonical repository URL as registered.
    pub canonical_url: String,
    /// Local checkout path hint, when known.
    pub local_path: Option<String>,
}

/// Parsed local repository registry file for one account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepositoriesFile {
    records: Vec<RepositoryRecord>,
}

impl RepositoriesFile {
    /// All records in file order.
    #[must_use]
    pub fn records(&self) -> &[RepositoryRecord] {
        &self.records
    }

    /// Reconstructed bindings of one project, in file order.
    pub fn bindings_for(
        &self,
        project_hrn: &Hrn,
    ) -> Result<Vec<RepositoryBinding>, RepoRegistryError> {
        self.records
            .iter()
            .filter(|record| record.project_hrn == project_hrn.canonical())
            .map(binding_from_record)
            .collect()
    }
}

fn invalid_record(path: &Path, message: String) -> RepoRegistryError {
    RepoRegistryError::Invalid(format!("{}: {message}", path.display()))
}

/// Splits one field of a file record, rejecting characters the
/// line format cannot represent verbatim.
fn file_field(value: &str, what: &str) -> Result<String, RepoRegistryError> {
    if value.contains('|')
        || value.contains('"')
        || value.contains('\\')
        || value.chars().any(char::is_control)
    {
        return Err(RepoRegistryError::Invalid(format!(
            "{what} {value:?} cannot be stored in the repositories file"
        )));
    }
    Ok(value.to_string())
}

fn render_repositories(file: &RepositoriesFile) -> Result<String, RepoRegistryError> {
    let mut content = String::from("version = 1\n");
    for record in &file.records {
        let project = file_field(&record.project_hrn, "project HRN")?;
        let binding = file_field(&record.binding_hrn, "binding HRN")?;
        let url = file_field(&record.canonical_url, "canonical URL")?;
        let path = match &record.local_path {
            Some(path) => file_field(path, "local path")?,
            None => String::new(),
        };
        content.push_str(&format!(
            "repository = \"{project}|{binding}|{url}|{path}\"\n"
        ));
    }
    Ok(content)
}

fn parse_repositories(content: &str, path: &Path) -> Result<RepositoriesFile, RepoRegistryError> {
    let mut records = Vec::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let separator = [line.find('='), line.find(':')]
            .into_iter()
            .flatten()
            .min()
            .ok_or_else(|| {
                invalid_record(
                    path,
                    format!("expected a `key = value` line, found {line:?}"),
                )
            })?;
        let key = line[..separator].trim();
        let value = line[separator + 1..]
            .trim()
            .trim_matches(|ch| ch == '"' || ch == '\'');
        if is_operational_authority_key(key) {
            return Err(invalid_record(
                path,
                format!(
                    "credential key {key:?} must not be stored in the repositories file; credentials come from the system secret store"
                ),
            ));
        }
        match key {
            "version" => {
                if value != "1" {
                    return Err(invalid_record(
                        path,
                        format!("unsupported repositories version {value:?}: expected 1"),
                    ));
                }
            }
            "repository" => {
                let parts: Vec<&str> = value.split('|').collect();
                // A persisted password must be rejected at load, with
                // no echo of the record (and therefore of the secret)
                // in the message.
                if parts.len() == 4 && has_credential_userinfo(parts[2]) {
                    return Err(invalid_record(
                        path,
                        "repository record carries credential userinfo in its URL; credentials must not be stored in the repositories file"
                            .to_string(),
                    ));
                }
                if parts.len() != 4 {
                    return Err(invalid_record(
                        path,
                        "repository record must have project|binding|url|path fields".to_string(),
                    ));
                }
                records.push(RepositoryRecord {
                    project_hrn: parts[0].to_string(),
                    binding_hrn: parts[1].to_string(),
                    canonical_url: parts[2].to_string(),
                    local_path: (!parts[3].is_empty()).then(|| parts[3].to_string()),
                });
            }
            // Unknown keys are ignored so newer files stay readable;
            // they carry no authority.
            _ => {}
        }
    }
    Ok(RepositoriesFile { records })
}

/// Loads the local repository registry of one account; a missing
/// file means no attachments yet.
pub fn load_repositories(
    dirs: &BoardsDirs,
    instance: &str,
    tenant: &str,
) -> Result<RepositoriesFile, RepoRegistryError> {
    let path = dirs.repositories_path(instance, tenant)?;
    if !path.is_file() {
        return Ok(RepositoriesFile::default());
    }
    let content = fs::read_to_string(&path).map_err(|error| io_error(&path, error.to_string()))?;
    parse_repositories(&content, &path)
}

fn save_repositories(path: &Path, file: &RepositoriesFile) -> Result<(), RepoRegistryError> {
    let content = render_repositories(file)?;
    write_atomic(path, &content).map_err(|message| io_error(path, message))
}

/// Parses a canonical HRN into its segments for binding rebuilds.
fn parse_hrn_canonical(
    canonical: &str,
) -> Result<(String, String, String, String, String, String), RepoRegistryError> {
    let invalid = || {
        RepoRegistryError::Invalid(format!(
            "malformed canonical HRN {canonical:?} in the repositories file"
        ))
    };
    let rest = canonical.strip_prefix("hrn:").ok_or_else(invalid)?;
    let mut segments = rest.splitn(5, ':');
    let partition = segments.next().ok_or_else(invalid)?.to_string();
    let service = segments.next().ok_or_else(invalid)?.to_string();
    let region = segments.next().ok_or_else(invalid)?.to_string();
    let account = segments.next().ok_or_else(invalid)?.to_string();
    let remainder = segments.next().ok_or_else(invalid)?;
    let (resource_type, resource_path) = remainder.split_once('/').ok_or_else(invalid)?;
    Ok((
        partition,
        service,
        region,
        account,
        resource_type.to_string(),
        resource_path.to_string(),
    ))
}

fn binding_from_record(record: &RepositoryRecord) -> Result<RepositoryBinding, RepoRegistryError> {
    let (partition, service, region, _account, resource_type, resource_path) =
        parse_hrn_canonical(&record.binding_hrn)?;
    if service != HRN_SERVICE || resource_type != HRN_REPOSITORY_TYPE {
        return Err(RepoRegistryError::Invalid(format!(
            "record {} is not a Boards repository binding",
            record.binding_hrn
        )));
    }
    // Defense in depth: records normally arrive through the parser,
    // which already rejects password userinfo; never rebuild a
    // binding around a secret either. The URL is not echoed.
    if has_credential_userinfo(&record.canonical_url) {
        return Err(RepoRegistryError::Invalid(format!(
            "record {} carries credential userinfo in its URL; credentials must not be stored in the repositories file",
            record.binding_hrn
        )));
    }
    let binding = RepositoryBinding::new(
        &partition,
        &region,
        &_account,
        &resource_path,
        CanonicalLocation::new(record.canonical_url.clone()).map_err(RepoRegistryError::from)?,
    )?;
    Ok(binding)
}

/// Attaches a binding to a project in the local registry file.
///
/// Repeating the attach with the same identity and repository URL is
/// an idempotent no-op ([`AttachOutcome::AlreadyAttached`]): the file
/// keeps exactly one record, optionally refreshing the local path
/// hint. Conflicts follow the pure core rules and leave the file
/// untouched. The binding and project accounts must match `tenant`,
/// the folder segment of the account.
pub fn attach_repository(
    dirs: &BoardsDirs,
    instance: &str,
    tenant: &str,
    project_hrn: &Hrn,
    binding: &RepositoryBinding,
    local_path: Option<&Path>,
) -> Result<AttachOutcome, RepoRegistryError> {
    let path = dirs.repositories_path(instance, tenant)?;
    if binding.account() != tenant || project_hrn.account() != tenant {
        return Err(RepoRegistryError::Invalid(format!(
            "binding or project account does not match tenant {tenant:?}"
        )));
    }
    // Same rejection as the clone path, applied before anything is
    // read or written: a URL with password userinfo is a secret and
    // must never reach the repositories file. The URL is not echoed
    // in the error. User-only userinfo (no password) stays accepted,
    // matching the existing clone policy.
    if has_credential_userinfo(binding.canonical_url().as_str()) {
        return Err(RepoRegistryError::Invalid(format!(
            "binding {} carries credential userinfo in its repository URL; credentials come from the system secret store",
            binding.hrn().canonical()
        )));
    }
    // Validate the storable spelling before touching the file.
    let _ = file_field(binding.canonical_url().as_str(), "canonical URL")?;
    let local_path_text = match local_path {
        Some(path) => Some(
            file_field(
                path.to_str().ok_or_else(|| {
                    RepoRegistryError::Invalid(format!(
                        "local path {} is not valid UTF-8",
                        path.display()
                    ))
                })?,
                "local path",
            )?
            .to_string(),
        ),
        None => None,
    };
    // Validate the remaining pieces that will be rendered.
    let _ = file_field(project_hrn.canonical().as_str(), "project HRN")?;
    let _ = file_field(binding.hrn().canonical().as_str(), "binding HRN")?;
    let mut file = load_repositories(dirs, instance, tenant)?;
    let existing = file.bindings_for(project_hrn)?;
    let (next, outcome) = attach_to_bindings(&existing, binding.clone())?;
    let mut known_paths: std::collections::BTreeMap<String, Option<String>> = file
        .records
        .iter()
        .filter(|record| record.project_hrn == project_hrn.canonical())
        .map(|record| (record.binding_hrn.clone(), record.local_path.clone()))
        .collect();
    if let Some(text) = &local_path_text {
        known_paths.insert(binding.hrn().canonical().to_string(), Some(text.clone()));
    }
    file.records
        .retain(|record| record.project_hrn != project_hrn.canonical());
    for attached in &next {
        file.records.push(RepositoryRecord {
            project_hrn: project_hrn.canonical().to_string(),
            binding_hrn: attached.hrn().canonical().to_string(),
            canonical_url: attached.canonical_url().as_str().to_string(),
            local_path: known_paths
                .get(attached.hrn().canonical().as_str())
                .cloned()
                .unwrap_or_default(),
        });
    }
    save_repositories(&path, &file)?;
    Ok(outcome)
}

/// Detaches a binding from a project in the local registry file and
/// returns the removed record.
///
/// Only the registry file is rewritten. The checkout named by the
/// record (and every other file) is preserved exactly: detaching
/// never deletes a working tree or its Git data.
pub fn detach_repository(
    dirs: &BoardsDirs,
    instance: &str,
    tenant: &str,
    project_hrn: &Hrn,
    binding_hrn: &Hrn,
) -> Result<RepositoryRecord, RepoRegistryError> {
    let path = dirs.repositories_path(instance, tenant)?;
    if binding_hrn.account() != tenant || project_hrn.account() != tenant {
        return Err(RepoRegistryError::Invalid(format!(
            "binding or project account does not match tenant {tenant:?}"
        )));
    }
    let mut file = load_repositories(dirs, instance, tenant)?;
    let removed = file
        .records
        .iter()
        .find(|record| {
            record.project_hrn == project_hrn.canonical()
                && record.binding_hrn == binding_hrn.canonical()
        })
        .cloned();
    let existing = file.bindings_for(project_hrn)?;
    let next = detach_from_bindings(&existing, binding_hrn)?;
    let removed = removed.ok_or(RepoRegistryError::Core(RegistryError::RepositoryNotFound))?;
    let known_paths: std::collections::BTreeMap<String, Option<String>> = file
        .records
        .iter()
        .filter(|record| record.project_hrn == project_hrn.canonical())
        .map(|record| (record.binding_hrn.clone(), record.local_path.clone()))
        .collect();
    file.records
        .retain(|record| record.project_hrn != project_hrn.canonical());
    for attached in &next {
        file.records.push(RepositoryRecord {
            project_hrn: project_hrn.canonical().to_string(),
            binding_hrn: attached.hrn().canonical().to_string(),
            canonical_url: attached.canonical_url().as_str().to_string(),
            local_path: known_paths
                .get(attached.hrn().canonical().as_str())
                .cloned()
                .unwrap_or_default(),
        });
    }
    save_repositories(&path, &file)?;
    Ok(removed)
}

/// Scans a directory tree for Git checkouts and reports their
/// identity facts as pure [`ObservedCheckout`] data.
///
/// Depth is relative to `scan_root` (the root itself is depth 0 and
/// is reported when it is a checkout). Hidden directories and `.git`
/// internals are not descended, symlinked directories are not
/// followed, and entries are visited in path order so previews are
/// deterministic. Identity comes from each checkout's remotes; a
/// checkout without remotes is still reported (the preview marks it
/// unidentifiable) instead of being guessed.
pub fn discover_repositories(
    scan_root: &Path,
    max_depth: usize,
) -> Result<Vec<ObservedCheckout>, RepoRegistryError> {
    if !scan_root.is_dir() {
        return Err(RepoRegistryError::Invalid(format!(
            "scan root {} is not a directory",
            scan_root.display()
        )));
    }
    let mut observed = Vec::new();
    discover_walk(scan_root, 0, max_depth, &mut observed);
    Ok(observed)
}

fn discover_walk(dir: &Path, depth: usize, max_depth: usize, observed: &mut Vec<ObservedCheckout>) {
    if dir.join(".git").symlink_metadata().is_ok() {
        let remotes: Vec<String> = git_remotes_at(dir)
            .iter()
            .map(|remote: &GitRemote| remote.url.clone())
            .collect();
        let common_dir = CheckoutIdentity::capture_at(dir)
            .and_then(|identity| identity.common_dir)
            .map(|path| path.display().to_string());
        observed.push(ObservedCheckout::new(
            dir.display().to_string(),
            remotes,
            common_dir,
        ));
    }
    if depth >= max_depth {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            !name.starts_with('.')
        })
        .collect();
    children.sort();
    for child in children {
        let Ok(metadata) = child.symlink_metadata() else {
            continue;
        };
        if metadata.is_dir() && !metadata.file_type().is_symlink() {
            discover_walk(&child, depth + 1, max_depth, observed);
        }
    }
}

/// Discovers checkouts under `scan_root` and previews them against
/// the registered bindings in one step (the pure classification of
/// [`preview_discoveries`]).
pub fn discover_preview(
    scan_root: &Path,
    max_depth: usize,
    registered: &[RepositoryBinding],
) -> Result<DiscoveryPreview, RepoRegistryError> {
    let observed = discover_repositories(scan_root, max_depth)?;
    Ok(preview_discoveries(registered, &observed))
}

/// Outcome of a selective clone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneOutcome {
    /// Destination that now holds (or already held) the clone.
    pub target: PathBuf,
    /// Action that was taken.
    pub action: CloneAction,
}

fn git_output(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn git_run(dir: Option<&Path>, args: &[String]) -> Result<std::process::Output, RepoRegistryError> {
    let mut command = Command::new("git");
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    command.args(args).stdin(Stdio::null());
    command.output().map_err(|error| RepoRegistryError::Io {
        path: "git".to_string(),
        message: format!("failed to run git: {error}"),
    })
}

fn has_credential_userinfo(url: &str) -> bool {
    let Some((_scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let authority = match rest.split_once('/') {
        Some((authority, _path)) => authority,
        None => rest,
    };
    match authority.rsplit_once('@') {
        Some((userinfo, _host)) => userinfo.contains(':'),
        None => false,
    }
}

fn remote_urls(dir: &Path) -> Vec<String> {
    git_remotes_at(dir)
        .iter()
        .map(|remote| remote.url.clone())
        .collect()
}

fn status_is_only_deletions(dir: &Path) -> bool {
    let Some(status) = git_output(dir, &["status", "--porcelain=v1"]) else {
        return false;
    };
    status.lines().all(|line| {
        let mut chars = line.chars();
        let (Some(x), Some(y)) = (chars.next(), chars.next()) else {
            return false;
        };
        (x == 'D' || y == 'D') && (x == ' ' || x == 'D') && (y == ' ' || y == 'D')
    })
}

/// Classifies a clone target by Git probes; see [`TargetState`].
fn classify_target(target: &Path, url: &str) -> TargetState {
    let metadata = match target.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(_) => return TargetState::Absent,
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return TargetState::ForeignNonEmpty;
    }
    let mut entries = match fs::read_dir(target) {
        Ok(entries) => entries,
        Err(_) => return TargetState::ForeignNonEmpty,
    };
    if entries.next().is_none() {
        return TargetState::EmptyDirectory;
    }
    if git_output(target, &["rev-parse", "--git-dir"]).is_none() {
        return TargetState::ForeignNonEmpty;
    }
    if !repository_identity_matches(url, &remote_urls(target)) {
        return TargetState::ForeignNonEmpty;
    }
    let head_ok = git_output(target, &["rev-parse", "--verify", "-q", "HEAD"]).is_some();
    let clean =
        git_output(target, &["status", "--porcelain=v1"]).is_some_and(|status| status.is_empty());
    if head_ok && clean {
        TargetState::MatchingClone
    } else {
        TargetState::PartialMatchingClone
    }
}

fn resume_partial(target: &Path, url: &str) -> Result<(), RepoRegistryError> {
    if !status_is_only_deletions(target) {
        return Err(RepoRegistryError::RefusedNonEmpty {
            path: target.display().to_string(),
        });
    }
    let remote_name = git_remotes_at(target)
        .iter()
        .find(|remote| repository_identity_matches(url, &[remote.url.clone()]))
        .map(|remote| remote.name.clone())
        .ok_or_else(|| RepoRegistryError::CloneFailed {
            url: url.to_string(),
            message: "no matching remote to fetch from".to_string(),
        })?;
    let fetch = git_run(
        Some(target),
        &[
            "fetch".to_string(),
            "--quiet".to_string(),
            remote_name.clone(),
        ],
    )?;
    if !fetch.status.success() {
        return Err(RepoRegistryError::CloneFailed {
            url: url.to_string(),
            message: String::from_utf8_lossy(&fetch.stderr).trim().to_string(),
        });
    }
    let checkout_target = if git_output(target, &["rev-parse", "--verify", "-q", "HEAD"]).is_some()
    {
        "HEAD".to_string()
    } else {
        format!("{remote_name}/HEAD")
    };
    let checkout = git_run(
        Some(target),
        &["checkout".to_string(), "-f".to_string(), checkout_target],
    )?;
    if !checkout.status.success() {
        return Err(RepoRegistryError::CloneFailed {
            url: url.to_string(),
            message: String::from_utf8_lossy(&checkout.stderr).trim().to_string(),
        });
    }
    Ok(())
}

/// Clones exactly one repository binding into `target`.
///
/// Only this binding is downloaded: sibling bindings of the project
/// are neither cloned nor scaffolded, and no Home structure is
/// created. A fresh clone runs in a staging sibling and is published
/// by rename only on success, so a failure leaves the target (and
/// every local tree) untouched and the call can simply be retried.
/// An already-cloned target downloads nothing. A partial matching
/// checkout whose only local state is missing tracked files is
/// completed in place (fetch plus forced checkout); any other local
/// work refuses without being overwritten.
pub fn clone_repository(
    binding: &RepositoryBinding,
    target: &Path,
) -> Result<CloneOutcome, RepoRegistryError> {
    let url = clone_url(binding.canonical_url().as_str());
    if has_credential_userinfo(&url) {
        return Err(RepoRegistryError::Invalid(format!(
            "clone URL for {} carries credential userinfo; credentials come from the system secret store",
            binding.hrn().canonical()
        )));
    }
    let Some(name) = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
    else {
        return Err(RepoRegistryError::Invalid(format!(
            "clone target {} has no final directory name",
            target.display()
        )));
    };
    if !valid_account_segment(&name) {
        return Err(RepoRegistryError::Invalid(format!(
            "clone target name {name:?} must be a single directory segment"
        )));
    }
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).map_err(|error| io_error(parent, error.to_string()))?;
    let state = classify_target(target, &url);
    match plan_clone(state) {
        CloneAction::AlreadyPresent => Ok(CloneOutcome {
            target: target.to_path_buf(),
            action: CloneAction::AlreadyPresent,
        }),
        CloneAction::RefuseNonEmpty => Err(RepoRegistryError::RefusedNonEmpty {
            path: target.display().to_string(),
        }),
        CloneAction::ResumeInPlace => {
            resume_partial(target, &url)?;
            Ok(CloneOutcome {
                target: target.to_path_buf(),
                action: CloneAction::ResumeInPlace,
            })
        }
        CloneAction::CloneFresh => {
            let staging = parent.join(format!(".{name}-hodei-clone-{}", std::process::id()));
            if staging.exists() {
                let _ = fs::remove_dir_all(&staging);
            }
            // Run inside the destination parent: the caller's cwd is
            // unrelated (often another checkout) and must not leak
            // into the clone.
            let clone = git_run(
                Some(parent),
                &[
                    "clone".to_string(),
                    "--quiet".to_string(),
                    url.clone(),
                    staging.display().to_string(),
                ],
            )?;
            if !clone.status.success() {
                let _ = fs::remove_dir_all(&staging);
                return Err(RepoRegistryError::CloneFailed {
                    url: url.clone(),
                    message: String::from_utf8_lossy(&clone.stderr).trim().to_string(),
                });
            }
            if state == TargetState::EmptyDirectory {
                // Succeeds only while the target is still empty.
                fs::remove_dir(target).map_err(|error| io_error(target, error.to_string()))?;
            }
            fs::rename(&staging, target).map_err(|error| {
                let _ = fs::remove_dir_all(&staging);
                io_error(target, error.to_string())
            })?;
            Ok(CloneOutcome {
                target: target.to_path_buf(),
                action: CloneAction::CloneFresh,
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::parse_board_association;
    use hodei_boards_core::{AttachOutcome, CloneAction, PreviewClassification};

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hodei-boards-repo-registry-{}-{tag}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(args)
            .current_dir(dir)
            .stdin(Stdio::null())
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn source_repo(parent: &Path, name: &str, content: &str) -> PathBuf {
        let dir = parent.join(name);
        fs::create_dir_all(&dir).expect("source dir");
        git(&dir, &["init", "-q", "-b", "main"]);
        git(&dir, &["config", "user.email", "test@example.invalid"]);
        git(&dir, &["config", "user.name", "Registry Test"]);
        fs::write(dir.join("README.md"), content).expect("seed readme");
        git(&dir, &["add", "README.md"]);
        git(&dir, &["commit", "-q", "-m", "test: seed"]);
        dir
    }

    fn binding(segment: &str, source: &Path) -> RepositoryBinding {
        RepositoryBinding::new(
            "hodei",
            "global",
            "acme",
            segment,
            CanonicalLocation::new(format!("file://{}", source.display())).expect("url"),
        )
        .expect("binding")
    }

    fn test_dirs(root: &Path) -> BoardsDirs {
        BoardsDirs {
            config_home: Some(root.join("config")),
            data_home: Some(root.join("data")),
            state_home: Some(root.join("state")),
            cache_home: Some(root.join("cache")),
            runtime_dir: None,
        }
    }

    fn project_hrn() -> Hrn {
        Hrn::new("hodei", "boards", "global", "acme", "Project", "HDB").expect("project hrn")
    }

    #[test]
    fn discover_preview_attach_idempotent_and_shared_scope() {
        let base = scratch("discover");
        let sources = base.join("sources");
        let work = base.join("work");
        fs::create_dir_all(&sources).expect("sources");
        fs::create_dir_all(&work).expect("work");
        let src_a = source_repo(&sources, "boards-src", "boards\n");
        let src_b = source_repo(&sources, "home-src", "home\n");
        git(
            &base,
            &[
                "clone",
                "-q",
                &format!("file://{}", src_a.display()),
                &work.join("alpha").display().to_string(),
            ],
        );
        git(
            &base,
            &[
                "clone",
                "-q",
                &format!("file://{}", src_a.display()),
                &work.join("alpha-copy").display().to_string(),
            ],
        );
        git(
            &base,
            &[
                "clone",
                "-q",
                &format!("file://{}", src_b.display()),
                &work.join("beta").display().to_string(),
            ],
        );
        fs::create_dir_all(work.join("plain")).expect("plain dir");

        let boards = binding("hodei-boards", &src_a);
        let home = binding("hodei-boards-home", &src_b);
        let preview = discover_preview(
            &work,
            DEFAULT_DISCOVER_DEPTH,
            &[boards.clone(), home.clone()],
        )
        .expect("preview");
        assert_eq!(preview.entries.len(), 3, "plain dir is not a checkout");
        let by_path: std::collections::BTreeMap<String, PreviewClassification> = preview
            .entries
            .iter()
            .map(|entry| (entry.path.clone(), entry.classification.clone()))
            .collect();
        let alpha = work.join("alpha").display().to_string();
        let alpha_copy = work.join("alpha-copy").display().to_string();
        let beta = work.join("beta").display().to_string();
        assert!(matches!(
            by_path.get(&alpha),
            Some(PreviewClassification::Ambiguous { .. })
        ));
        assert!(matches!(
            by_path.get(&alpha_copy),
            Some(PreviewClassification::Ambiguous { .. })
        ));
        assert!(matches!(
            by_path.get(&beta),
            Some(PreviewClassification::AlreadyPresent { .. })
        ));
        let observed = discover_repositories(&work, DEFAULT_DISCOVER_DEPTH).expect("observed");
        assert!(observed.iter().all(|entry| entry.common_dir.is_some()));

        // Both checkouts carry the same committed scope: one project,
        // one source of work, reached from either repository.
        let board_text =
            "version = 1\n[board]\ninstance = \"hodei.example\"\ntenant = \"acme\"\nproject = \"boards\"\nsource = \"home-repo-hdb\"\n";
        for checkout in ["alpha", "beta"] {
            fs::write(work.join(checkout).join(".board"), board_text).expect("write .board");
            let parsed = parse_board_association(
                &fs::read_to_string(work.join(checkout).join(".board")).expect("read .board"),
                &work.join(checkout).join(".board"),
            )
            .expect("parse .board");
            assert_eq!(parsed.instance.as_deref(), Some("hodei.example"));
            assert_eq!(parsed.tenant.as_deref(), Some("acme"));
            assert_eq!(parsed.project.as_deref(), Some("boards"));
            assert_eq!(parsed.source.as_deref(), Some("home-repo-hdb"));
        }

        let dirs = test_dirs(&base);
        let project = project_hrn();
        assert_eq!(
            attach_repository(
                &dirs,
                "hodei.example",
                "acme",
                &project,
                &boards,
                Some(&work.join("alpha"))
            )
            .expect("attach boards"),
            AttachOutcome::Attached
        );
        assert_eq!(
            attach_repository(
                &dirs,
                "hodei.example",
                "acme",
                &project,
                &boards,
                Some(&work.join("alpha"))
            )
            .expect("attach boards again"),
            AttachOutcome::AlreadyAttached
        );
        assert_eq!(
            attach_repository(
                &dirs,
                "hodei.example",
                "acme",
                &project,
                &home,
                Some(&work.join("beta"))
            )
            .expect("attach home"),
            AttachOutcome::Attached
        );
        let loaded = load_repositories(&dirs, "hodei.example", "acme").expect("reload registry");
        assert_eq!(
            loaded.records().len(),
            2,
            "repeat attach must not duplicate"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn selective_clone_partial_resume_and_detach_preserves() {
        let base = scratch("clone");
        let sources = base.join("sources");
        let parent = base.join("parent");
        fs::create_dir_all(&sources).expect("sources");
        fs::create_dir_all(&parent).expect("parent");
        let src_a = source_repo(&sources, "boards-src", "boards\n");
        let src_b = source_repo(&sources, "home-src", "home\n");
        let boards = binding("hodei-boards", &src_a);
        let home = binding("hodei-boards-home", &src_b);

        // Cloning one requested repository downloads only that one:
        // the sibling binding is not cloned and no Home tree appears.
        let target = parent.join("boards");
        let outcome = clone_repository(&boards, &target).expect("clone boards");
        assert_eq!(outcome.action, CloneAction::CloneFresh);
        assert_eq!(
            fs::read_to_string(target.join("README.md")).expect("cloned readme"),
            "boards\n"
        );
        assert!(
            !parent.join("home").exists(),
            "sibling repo must not be cloned"
        );
        assert!(
            !parent.join("hodei-boards-home").exists(),
            "no Home structure must be generated"
        );
        assert_eq!(
            clone_repository(&boards, &target)
                .expect("clone again")
                .action,
            CloneAction::AlreadyPresent
        );

        // A failed clone leaves no target and no staging behind, so
        // the same call can simply be retried with a fixed remote.
        let broken = RepositoryBinding::new(
            "hodei",
            "global",
            "acme",
            "broken",
            CanonicalLocation::new("file:///nonexistent-hdb71/repo.git").expect("url"),
        )
        .expect("broken binding");
        let retry_target = parent.join("retry");
        let failure = clone_repository(&broken, &retry_target).expect_err("broken clone fails");
        assert!(matches!(failure, RepoRegistryError::CloneFailed { .. }));
        assert!(!retry_target.exists(), "failed clone must leave no target");
        let leftovers: Vec<String> = fs::read_dir(&parent)
            .expect("parent entries")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("hodei-clone"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "staging must be cleaned: {leftovers:?}"
        );
        assert_eq!(
            clone_repository(&boards, &retry_target)
                .expect("retry succeeds")
                .action,
            CloneAction::CloneFresh
        );

        // A foreign non-empty tree is refused and preserved verbatim.
        let foreign = parent.join("foreign");
        fs::create_dir_all(&foreign).expect("foreign dir");
        fs::write(foreign.join("keep.txt"), "mine\n").expect("seed keep");
        let refusal = clone_repository(&boards, &foreign).expect_err("foreign target refused");
        assert!(matches!(refusal, RepoRegistryError::RefusedNonEmpty { .. }));
        assert_eq!(
            fs::read_to_string(foreign.join("keep.txt")).expect("keep preserved"),
            "mine\n"
        );

        // An interrupted (--no-checkout) matching clone resumes in
        // place, while local work on top of a partial stops the resume.
        let partial = parent.join("partial");
        git(
            &base,
            &[
                "clone",
                "-q",
                "--no-checkout",
                &format!("file://{}", src_a.display()),
                &partial.display().to_string(),
            ],
        );
        assert!(!partial.join("README.md").exists());
        let resumed = clone_repository(&boards, &partial).expect("resume partial");
        assert_eq!(resumed.action, CloneAction::ResumeInPlace);
        assert_eq!(
            fs::read_to_string(partial.join("README.md")).expect("resumed readme"),
            "boards\n"
        );
        let dirty = parent.join("dirty");
        git(
            &base,
            &[
                "clone",
                "-q",
                "--no-checkout",
                &format!("file://{}", src_a.display()),
                &dirty.display().to_string(),
            ],
        );
        fs::write(dirty.join("README.md"), "mine\n").expect("seed local readme");
        let dirty_refusal = clone_repository(&boards, &dirty).expect_err("dirty partial refused");
        assert!(matches!(
            dirty_refusal,
            RepoRegistryError::RefusedNonEmpty { .. }
        ));
        assert_eq!(
            fs::read_to_string(dirty.join("README.md")).expect("local readme preserved"),
            "mine\n"
        );

        // Detaching removes only the registry record: the clone, its
        // Git data and its files stay exactly as they were.
        let dirs = test_dirs(&base);
        let project = project_hrn();
        attach_repository(
            &dirs,
            "hodei.example",
            "acme",
            &project,
            &boards,
            Some(&target),
        )
        .expect("attach for detach");
        attach_repository(&dirs, "hodei.example", "acme", &project, &home, None)
            .expect("attach sibling");
        let removed = detach_repository(&dirs, "hodei.example", "acme", &project, boards.hrn())
            .expect("detach boards");
        assert_eq!(
            removed.local_path.as_deref(),
            Some(target.to_str().expect("utf8 path"))
        );
        let loaded = load_repositories(&dirs, "hodei.example", "acme").expect("reload registry");
        assert_eq!(loaded.records().len(), 1, "only the sibling record remains");
        assert_eq!(
            fs::read_to_string(target.join("README.md")).expect("clone preserved"),
            "boards\n"
        );
        assert!(target.join(".git").exists(), "Git data must be preserved");
        let again = detach_repository(&dirs, "hodei.example", "acme", &project, boards.hrn())
            .expect_err("second detach reports absence");
        assert_eq!(
            again,
            RepoRegistryError::Core(RegistryError::RepositoryNotFound)
        );
        let _ = fs::remove_dir_all(&base);
    }

    fn url_binding(segment: &str, url: &str) -> RepositoryBinding {
        RepositoryBinding::new(
            "hodei",
            "global",
            "acme",
            segment,
            CanonicalLocation::new(url).expect("url"),
        )
        .expect("binding")
    }

    #[test]
    fn attach_rejects_password_userinfo_without_touching_the_file() {
        let base = scratch("userinfo-attach");
        let dirs = test_dirs(&base);
        let project = project_hrn();
        let file_path = dirs
            .repositories_path("hodei.example", "acme")
            .expect("registry path");
        let secret = url_binding("secret-repo", "https://user:s3cret@host.invalid/x.git");

        // Same rejection as the clone path, at attach time: no record
        // is written and the secret never appears in the error.
        let error = attach_repository(&dirs, "hodei.example", "acme", &project, &secret, None)
            .expect_err("password userinfo must be rejected at attach");
        assert!(matches!(error, RepoRegistryError::Invalid(_)), "{error:?}");
        assert!(
            !error.to_string().contains("s3cret"),
            "error must not echo the secret: {error}"
        );
        assert!(!file_path.exists(), "rejected attach must write nothing");

        // With an existing registry, a rejected attach leaves the
        // file byte for byte intact.
        let clean = url_binding("clean-repo", "https://host.invalid/clean.git");
        assert_eq!(
            attach_repository(&dirs, "hodei.example", "acme", &project, &clean, None)
                .expect("clean attach"),
            AttachOutcome::Attached
        );
        let before = fs::read_to_string(&file_path).expect("registry content");
        let error = attach_repository(&dirs, "hodei.example", "acme", &project, &secret, None)
            .expect_err("password userinfo must stay rejected");
        assert!(!error.to_string().contains("s3cret"), "{error}");
        assert_eq!(
            fs::read_to_string(&file_path).expect("registry content after rejection"),
            before,
            "rejected attach must leave the file intact"
        );

        // Existing policy for user-only userinfo (no password): it is
        // an identity, not a secret, and stays accepted — on attach
        // exactly as on clone.
        let user_only = url_binding("user-repo", "https://user@host.invalid/y.git");
        assert_eq!(
            attach_repository(&dirs, "hodei.example", "acme", &project, &user_only, None)
                .expect("user-only userinfo attach"),
            AttachOutcome::Attached
        );
        let loaded = load_repositories(&dirs, "hodei.example", "acme").expect("reload");
        assert_eq!(loaded.records().len(), 2);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn load_rejects_persisted_password_userinfo_without_echoing_it() {
        let base = scratch("userinfo-load");
        let dirs = test_dirs(&base);
        let file_path = dirs
            .repositories_path("hodei.example", "acme")
            .expect("registry path");
        fs::create_dir_all(file_path.parent().expect("tenant dir")).expect("tenant dir");
        fs::write(
            &file_path,
            "version = 1\nrepository = \"hrn:hodei:boards:global:acme:Project/HDB|hrn:hodei:boards:global:acme:Repository/x|https://user:s3cret@host.invalid/x.git|\"\n",
        )
        .expect("poisoned registry");

        let error = load_repositories(&dirs, "hodei.example", "acme")
            .expect_err("persisted password userinfo must be rejected at load");
        assert!(matches!(error, RepoRegistryError::Invalid(_)), "{error:?}");
        assert!(
            !error.to_string().contains("s3cret"),
            "error must not echo the secret: {error}"
        );
        assert!(
            error.to_string().contains(&file_path.display().to_string()),
            "error must name its origin: {error}"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn partial_clone_without_registry_and_detach_preserving_data() {
        let base = scratch("partial-detach");
        let sources = base.join("sources");
        let parent = base.join("parent");
        fs::create_dir_all(&sources).expect("sources");
        fs::create_dir_all(&parent).expect("parent");
        let src_a = source_repo(&sources, "boards-src", "boards\n");
        let boards = binding("hodei-boards", &src_a);
        let dirs = test_dirs(&base);
        let project = project_hrn();

        // A matching clone left halfway (--no-checkout) is not
        // registered halfway either: the registry stays empty.
        let partial = parent.join("partial");
        git(
            &base,
            &[
                "clone",
                "-q",
                "--no-checkout",
                &format!("file://{}", src_a.display()),
                &partial.display().to_string(),
            ],
        );
        assert!(!partial.join("README.md").exists());
        let loaded =
            load_repositories(&dirs, "hodei.example", "acme").expect("registry after partial");
        assert!(
            loaded.records().is_empty(),
            "a half clone must leave no half registry"
        );

        // A failed fresh clone also registers nothing and leaves no
        // target or staging behind.
        let broken = RepositoryBinding::new(
            "hodei",
            "global",
            "acme",
            "broken",
            CanonicalLocation::new("file:///nonexistent-hdb190/repo.git").expect("url"),
        )
        .expect("broken binding");
        let retry_target = parent.join("retry");
        let failure = clone_repository(&broken, &retry_target).expect_err("broken clone fails");
        assert!(matches!(failure, RepoRegistryError::CloneFailed { .. }));
        assert!(!retry_target.exists(), "failed clone must leave no target");
        let leftovers: Vec<String> = fs::read_dir(&parent)
            .expect("parent entries")
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains("hodei-clone"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "staging must be cleaned: {leftovers:?}"
        );
        let loaded =
            load_repositories(&dirs, "hodei.example", "acme").expect("registry after failed clone");
        assert!(
            loaded.records().is_empty(),
            "a failed clone must leave no registry record"
        );

        // The half clone is still discoverable by stable identity,
        // attaches cleanly, and only then completes in place; the
        // clone step itself creates no second record.
        let preview = discover_preview(
            &parent,
            DEFAULT_DISCOVER_DEPTH,
            std::slice::from_ref(&boards),
        )
        .expect("preview partial");
        assert_eq!(preview.entries.len(), 1);
        assert_eq!(
            preview.entries[0].classification,
            PreviewClassification::AlreadyPresent {
                binding_hrn: boards.hrn().clone(),
            }
        );
        assert_eq!(
            attach_repository(
                &dirs,
                "hodei.example",
                "acme",
                &project,
                &boards,
                Some(&partial),
            )
            .expect("attach partial"),
            AttachOutcome::Attached
        );
        let resumed = clone_repository(&boards, &partial).expect("resume partial");
        assert_eq!(resumed.action, CloneAction::ResumeInPlace);
        assert_eq!(
            fs::read_to_string(partial.join("README.md")).expect("resumed readme"),
            "boards\n"
        );
        let loaded =
            load_repositories(&dirs, "hodei.example", "acme").expect("registry after resume");
        assert_eq!(loaded.records().len(), 1, "completion must not duplicate");

        // Detaching rewrites only the registry file: the working
        // tree and its Git data survive byte for byte, a second
        // detach reports absence, and the repo attaches cleanly
        // again afterwards.
        let readme_before =
            fs::read_to_string(partial.join("README.md")).expect("readme before detach");
        let head_before =
            fs::read_to_string(partial.join(".git").join("HEAD")).expect("head before detach");
        let removed = detach_repository(&dirs, "hodei.example", "acme", &project, boards.hrn())
            .expect("detach boards");
        assert_eq!(
            removed.local_path.as_deref(),
            Some(partial.to_str().expect("utf8 path"))
        );
        let loaded =
            load_repositories(&dirs, "hodei.example", "acme").expect("registry after detach");
        assert!(loaded.records().is_empty(), "detach removes the record");
        assert_eq!(
            fs::read_to_string(partial.join("README.md")).expect("readme after detach"),
            readme_before,
            "detach must preserve the working tree"
        );
        assert_eq!(
            fs::read_to_string(partial.join(".git").join("HEAD")).expect("head after detach"),
            head_before,
            "detach must preserve Git data"
        );
        let again = detach_repository(&dirs, "hodei.example", "acme", &project, boards.hrn())
            .expect_err("second detach reports absence");
        assert_eq!(
            again,
            RepoRegistryError::Core(RegistryError::RepositoryNotFound)
        );
        assert_eq!(
            attach_repository(
                &dirs,
                "hodei.example",
                "acme",
                &project,
                &boards,
                Some(&partial),
            )
            .expect("reattach after detach"),
            AttachOutcome::Attached
        );

        // A persisted password userinfo is still rejected at load,
        // without echoing the secret.
        let file_path = dirs
            .repositories_path("hodei.example", "acme")
            .expect("registry path");
        fs::write(
            &file_path,
            "version = 1\nrepository = \"hrn:hodei:boards:global:acme:Project/HDB|hrn:hodei:boards:global:acme:Repository/x|https://user:s3cret@host.invalid/x.git|\"\n",
        )
        .expect("poisoned registry");
        let error = load_repositories(&dirs, "hodei.example", "acme")
            .expect_err("persisted password userinfo must be rejected at load");
        assert!(matches!(error, RepoRegistryError::Invalid(_)), "{error:?}");
        assert!(
            !error.to_string().contains("s3cret"),
            "error must not echo the secret: {error}"
        );
        let _ = fs::remove_dir_all(&base);
    }
}
