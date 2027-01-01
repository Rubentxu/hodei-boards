//! Attaching a binding to a project in the local registry file.

use std::path::Path;

use hodei_boards_core::{attach_to_bindings, AttachOutcome, RepositoryBinding};
use hodei_hrn::Hrn;

use crate::workspace::BoardsDirs;

use super::record::{
    file_field, has_credential_userinfo, load_repositories, save_repositories, RepositoryRecord,
};
use super::RepoRegistryError;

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
            subdirectory: attached.subdirectory().cloned(),
        });
    }
    save_repositories(&path, &file)?;
    Ok(outcome)
}
