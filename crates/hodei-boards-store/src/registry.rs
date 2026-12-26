//! Tenant-scoped registry storage port and an in-memory adapter.
//!
//! The port stores projects, task sources and views keyed by the verified
//! account plus the resource identity. Lookups are always scoped by the
//! account the calling use case derives from `VerifiedContext`; there is no
//! unscoped lookup that could cross tenants.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Mutex;

use hodei_boards_core::{BacklogSource, BoardView, Project, SourceId};
use hodei_hrn::Hrn;

/// Storage failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StoreError {
    /// The same identity is already registered with different content.
    Conflict(String),
    /// The in-memory lock was poisoned by a previous panic.
    Poisoned,
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict(identity) => write!(f, "conflicting registration for {identity}"),
            Self::Poisoned => f.write_str("registry store lock poisoned"),
        }
    }
}

impl std::error::Error for StoreError {}

/// Persistence port for the tenant-scoped registry.
pub trait RegistryStore: Send + Sync {
    /// Registers a task source. Re-registering identical content is
    /// idempotent; different content under the same sourceId is a conflict.
    fn insert_source(&self, source: BacklogSource) -> Result<(), StoreError>;

    /// Looks up a source by account and stable sourceId.
    fn source(
        &self,
        account: &str,
        source_id: &SourceId,
    ) -> Result<Option<BacklogSource>, StoreError>;

    /// Lists the active task sources of an account. Views are never included.
    fn list_sources(&self, account: &str) -> Result<Vec<BacklogSource>, StoreError>;

    /// Registers a project. Re-registering identical content is idempotent;
    /// different content under the same HRN is a conflict.
    fn insert_project(&self, project: Project) -> Result<(), StoreError>;

    /// Looks up a project by account and canonical HRN.
    fn project(&self, account: &str, project_hrn: &Hrn) -> Result<Option<Project>, StoreError>;

    /// Replaces an already-registered project with the same HRN, for
    /// example after attaching or detaching one repository binding
    /// (HDB-71). Replacing an unregistered identity conflicts instead
    /// of silently creating it, so callers must load before replacing.
    fn replace_project(&self, project: Project) -> Result<(), StoreError>;

    /// Lists the projects of an account.
    fn list_projects(&self, account: &str) -> Result<Vec<Project>, StoreError>;

    /// Registers a view. Views live in their own collection and never create
    /// or modify a task source.
    fn insert_view(&self, view: BoardView) -> Result<(), StoreError>;

    /// Looks up a view by account and canonical HRN.
    fn view(&self, account: &str, view_hrn: &Hrn) -> Result<Option<BoardView>, StoreError>;

    /// Lists the views of an account.
    fn list_views(&self, account: &str) -> Result<Vec<BoardView>, StoreError>;
}

#[derive(Debug, Default)]
struct RegistryState {
    sources: BTreeMap<(String, String), BacklogSource>,
    projects: BTreeMap<(String, String), Project>,
    views: BTreeMap<(String, String), BoardView>,
}

/// In-memory adapter for [`RegistryStore`].
///
/// It keeps everything in process memory for tests and single-process
/// composition; no canonical source tree is cached here.
#[derive(Debug, Default)]
pub struct InMemoryRegistryStore {
    state: Mutex<RegistryState>,
}

impl InMemoryRegistryStore {
    /// Creates an empty in-memory registry store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl RegistryStore for InMemoryRegistryStore {
    fn insert_source(&self, source: BacklogSource) -> Result<(), StoreError> {
        let mut state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        let key = (source.account().to_string(), source.source_id().to_string());
        match state.sources.get(&key) {
            Some(existing) if existing == &source => Ok(()),
            Some(_) => Err(StoreError::Conflict(source.hrn().canonical())),
            None => {
                state.sources.insert(key, source);
                Ok(())
            }
        }
    }

    fn source(
        &self,
        account: &str,
        source_id: &SourceId,
    ) -> Result<Option<BacklogSource>, StoreError> {
        let state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        Ok(state
            .sources
            .get(&(account.to_string(), source_id.to_string()))
            .cloned())
    }

    fn list_sources(&self, account: &str) -> Result<Vec<BacklogSource>, StoreError> {
        let state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        Ok(state
            .sources
            .iter()
            .filter(|((owner, _), _)| owner == account)
            .map(|(_, source)| source.clone())
            .collect())
    }

    fn insert_project(&self, project: Project) -> Result<(), StoreError> {
        let mut state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        let key = (project.account().to_string(), project.hrn().canonical());
        match state.projects.get(&key) {
            Some(existing) if existing == &project => Ok(()),
            Some(_) => Err(StoreError::Conflict(project.hrn().canonical())),
            None => {
                state.projects.insert(key, project);
                Ok(())
            }
        }
    }

    fn project(&self, account: &str, project_hrn: &Hrn) -> Result<Option<Project>, StoreError> {
        let state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        Ok(state
            .projects
            .get(&(account.to_string(), project_hrn.canonical()))
            .cloned())
    }

    fn replace_project(&self, project: Project) -> Result<(), StoreError> {
        let mut state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        let key = (project.account().to_string(), project.hrn().canonical());
        match state.projects.get(&key) {
            Some(_) => {
                state.projects.insert(key, project);
                Ok(())
            }
            None => Err(StoreError::Conflict(project.hrn().canonical())),
        }
    }

    fn list_projects(&self, account: &str) -> Result<Vec<Project>, StoreError> {
        let state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        Ok(state
            .projects
            .iter()
            .filter(|((owner, _), _)| owner == account)
            .map(|(_, project)| project.clone())
            .collect())
    }

    fn insert_view(&self, view: BoardView) -> Result<(), StoreError> {
        let mut state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        let key = (view.account().to_string(), view.hrn().canonical());
        match state.views.get(&key) {
            Some(existing) if existing == &view => Ok(()),
            Some(_) => Err(StoreError::Conflict(view.hrn().canonical())),
            None => {
                state.views.insert(key, view);
                Ok(())
            }
        }
    }

    fn view(&self, account: &str, view_hrn: &Hrn) -> Result<Option<BoardView>, StoreError> {
        let state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        Ok(state
            .views
            .get(&(account.to_string(), view_hrn.canonical()))
            .cloned())
    }

    fn list_views(&self, account: &str) -> Result<Vec<BoardView>, StoreError> {
        let state = self.state.lock().map_err(|_| StoreError::Poisoned)?;
        Ok(state
            .views
            .iter()
            .filter(|((owner, _), _)| owner == account)
            .map(|(_, view)| view.clone())
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hodei_boards_core::{
        AuthorityMode, CanonicalLocation, RepositoryBinding, SourceCapabilities,
    };

    fn source(account: &str, location: &str) -> BacklogSource {
        BacklogSource::new(
            "hodei",
            "global",
            account,
            SourceId::new("home-repo-hdb").expect("source id"),
            CanonicalLocation::new(location).expect("location"),
            AuthorityMode::Owner,
            SourceCapabilities::read_write(),
        )
        .expect("source")
    }

    #[test]
    fn lookups_are_scoped_by_account() {
        let store = InMemoryRegistryStore::new();
        store
            .insert_source(source("acme", "git+https://host/acme/home.git"))
            .expect("insert");
        let id = SourceId::new("home-repo-hdb").expect("source id");
        assert!(store.source("acme", &id).expect("lookup").is_some());
        assert!(store.source("other", &id).expect("lookup").is_none());
        assert_eq!(store.list_sources("other").expect("list").len(), 0);
    }

    #[test]
    fn same_identity_with_different_content_conflicts() {
        let store = InMemoryRegistryStore::new();
        store
            .insert_source(source("acme", "git+https://host/acme/home.git"))
            .expect("insert");
        store
            .insert_source(source("acme", "git+https://host/acme/home.git"))
            .expect("idempotent");
        assert!(matches!(
            store.insert_source(source("acme", "git+https://host/acme/other.git")),
            Err(StoreError::Conflict(_))
        ));
    }

    #[test]
    fn views_never_create_sources_and_projects_keep_all_repositories() {
        let store = InMemoryRegistryStore::new();
        let task_source = source("acme", "git+https://host/acme/home.git");
        store
            .insert_source(task_source.clone())
            .expect("insert source");
        let repo_a = RepositoryBinding::new(
            "hodei",
            "global",
            "acme",
            "boards",
            CanonicalLocation::new("https://host/acme/boards.git").expect("url"),
        )
        .expect("repo");
        let repo_b = RepositoryBinding::new(
            "hodei",
            "global",
            "acme",
            "home",
            CanonicalLocation::new("https://host/acme/home.git").expect("url"),
        )
        .expect("repo");
        let project = Project::new(
            "hodei",
            "global",
            "acme",
            "HDB",
            "Hodei Boards",
            task_source.source_id().clone(),
            vec![repo_a, repo_b],
        )
        .expect("project");
        store
            .insert_project(project.clone())
            .expect("insert project");
        let view = BoardView::new(
            "hodei",
            "global",
            "acme",
            "main",
            "Main",
            project.hrn().clone(),
            task_source.source_id().clone(),
        )
        .expect("view");
        store.insert_view(view).expect("insert view");

        assert_eq!(store.list_sources("acme").expect("sources").len(), 1);
        assert_eq!(
            store
                .project("acme", project.hrn())
                .expect("project")
                .expect("some")
                .repositories()
                .len(),
            2
        );
        assert!(store
            .source("acme", &SourceId::new("main").expect("id"))
            .expect("lookup")
            .is_none());
        assert_eq!(store.list_views("acme").expect("views").len(), 1);
    }

    #[test]
    fn replace_project_updates_bindings_and_rejects_absent_identities() {
        let store = InMemoryRegistryStore::new();
        let task_source = source("acme", "git+https://host/acme/home.git");
        let repo_a = RepositoryBinding::new(
            "hodei",
            "global",
            "acme",
            "boards",
            CanonicalLocation::new("https://host/acme/boards.git").expect("url"),
        )
        .expect("repo");
        let repo_b = RepositoryBinding::new(
            "hodei",
            "global",
            "acme",
            "home",
            CanonicalLocation::new("https://host/acme/home.git").expect("url"),
        )
        .expect("repo");
        let project = Project::new(
            "hodei",
            "global",
            "acme",
            "HDB",
            "Hodei Boards",
            task_source.source_id().clone(),
            vec![repo_a],
        )
        .expect("project");
        // Replacing an unregistered identity conflicts.
        assert!(matches!(
            store.replace_project(project.clone()),
            Err(StoreError::Conflict(_))
        ));
        store.insert_project(project.clone()).expect("insert");
        let (updated, _) = project
            .with_repository(repo_b.clone())
            .expect("attach second repo");
        store.replace_project(updated.clone()).expect("replace");
        let loaded = store
            .project("acme", project.hrn())
            .expect("load")
            .expect("some");
        assert_eq!(loaded.repositories().len(), 2);
        assert_eq!(loaded, updated);
    }
}
