//! The logical repository registry file: records, rendering,
//! parsing and load/save of `repositories.toml`.

use std::fmt;
use std::fs;
use std::path::Path;

use hodei_boards_core::extension::is_operational_authority_key;
use hodei_boards_core::{
    CanonicalLocation, RepositoryBinding, RepositorySubdirectory, HRN_REPOSITORY_TYPE, HRN_SERVICE,
    REDACTED_USERINFO_TOKEN,
};
use hodei_hrn::Hrn;

use crate::workspace::{write_atomic, BoardsDirs};

use super::{io_error, RepoRegistryError};

/// One locally attached repository binding.
///
/// `project_hrn` and `binding_hrn` are canonical HRNs; together with
/// the instance/tenant folder of the registry file they compose the
/// stable identity. `subdirectory` is the portable monorepo project
/// root within the repository. `local_path` is the legacy checkout
/// path hint when the adapter knows one; identity never depends on it,
/// and the portable export omits both the local path and credentials.
#[derive(Clone, PartialEq, Eq)]
pub struct RepositoryRecord {
    /// Canonical HRN of the project the binding belongs to.
    pub project_hrn: String,
    /// Canonical HRN of the repository binding.
    pub binding_hrn: String,
    /// Canonical repository URL as registered.
    pub canonical_url: String,
    /// Local checkout path hint, when known.
    pub local_path: Option<String>,
    /// Portable project root within the repository, when not the root.
    pub subdirectory: Option<RepositorySubdirectory>,
}

impl fmt::Debug for RepositoryRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Debug output must never publish the local checkout path or
        // URL userinfo: the URL is shown redacted exactly as in the
        // portable export, and a present local path collapses to a
        // non-identifying marker. A malformed URL is not echoed raw.
        let redacted_url = CanonicalLocation::new(self.canonical_url.clone())
            .map(|location| location.redacted())
            .unwrap_or_else(|_| "<redacted>".to_string());
        f.debug_struct("RepositoryRecord")
            .field("project_hrn", &self.project_hrn)
            .field("binding_hrn", &self.binding_hrn)
            .field("canonical_url", &redacted_url)
            .field("local_path", &self.local_path.as_ref().map(|_| "<local>"))
            .field("subdirectory", &self.subdirectory)
            .finish()
    }
}

/// Parsed local repository registry file for one account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepositoriesFile {
    pub(crate) records: Vec<RepositoryRecord>,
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
pub(crate) fn file_field(value: &str, what: &str) -> Result<String, RepoRegistryError> {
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
        match &record.subdirectory {
            Some(subdirectory) => {
                let subdirectory = file_field(subdirectory.as_str(), "subdirectory")?;
                content.push_str(&format!(
                    "repository = \"{project}|{binding}|{url}|{path}|{subdirectory}\"\n"
                ));
            }
            None => content.push_str(&format!(
                "repository = \"{project}|{binding}|{url}|{path}\"\n"
            )),
        }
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
                if (parts.len() == 4 || parts.len() == 5) && has_credential_userinfo(parts[2]) {
                    return Err(invalid_record(
                        path,
                        "repository record carries credential userinfo in its URL; credentials must not be stored in the repositories file"
                            .to_string(),
                    ));
                }
                if parts.len() != 4 && parts.len() != 5 {
                    return Err(invalid_record(
                        path,
                        "repository record must have project|binding|url|path fields".to_string(),
                    ));
                }
                let subdirectory = match parts.get(4) {
                    Some(raw) if !raw.is_empty() => {
                        Some(RepositorySubdirectory::new(*raw).map_err(|error| {
                            invalid_record(path, format!("invalid subdirectory: {error}"))
                        })?)
                    }
                    _ => None,
                };
                records.push(RepositoryRecord {
                    project_hrn: parts[0].to_string(),
                    binding_hrn: parts[1].to_string(),
                    canonical_url: parts[2].to_string(),
                    local_path: (!parts[3].is_empty()).then(|| parts[3].to_string()),
                    subdirectory,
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

pub(crate) fn save_repositories(
    path: &Path,
    file: &RepositoriesFile,
) -> Result<(), RepoRegistryError> {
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
    )?
    .with_subdirectory(record.subdirectory.clone());
    Ok(binding)
}

pub(crate) fn has_credential_userinfo(url: &str) -> bool {
    let Some((_scheme, rest)) = url.split_once("://") else {
        // Scheme-less values can still carry credential userinfo in
        // their first segment (`user:password@host`); the colon must
        // precede the `@`, so scp-like `git@host:path` is not flagged.
        // CanonicalLocation::new refuses the same form in core.
        let head = url.split('/').next().unwrap_or(url);
        return match head.rsplit_once('@') {
            Some((userinfo, _host)) => {
                userinfo.contains(':') || userinfo.contains(REDACTED_USERINFO_TOKEN)
            }
            None => false,
        };
    };
    let authority = match rest.split_once('/') {
        Some((authority, _path)) => authority,
        None => rest,
    };
    match authority.rsplit_once('@') {
        Some((userinfo, _host)) => {
            userinfo.contains(':') || userinfo.contains(REDACTED_USERINFO_TOKEN)
        }
        None => false,
    }
}
