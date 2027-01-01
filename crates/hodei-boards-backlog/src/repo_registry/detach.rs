//! Detaching a binding from a project in the local registry file.

use hodei_boards_core::{detach_from_bindings, RegistryError};
use hodei_hrn::Hrn;

use crate::workspace::BoardsDirs;

use super::record::{load_repositories, save_repositories, RepositoryRecord};
use super::RepoRegistryError;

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
            subdirectory: attached.subdirectory().cloned(),
        });
    }
    save_repositories(&path, &file)?;
    Ok(removed)
}
