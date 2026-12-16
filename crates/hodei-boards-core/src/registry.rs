//! Tenant-scoped registry of projects, task sources, repository bindings and views.
//!
//! Every resource is identified by a canonical HRN owned by `hodei-hrn`. The
//! account field of that HRN is the tenant boundary; the registry never stores
//! an account independent from the resource identity. A `BoardView` is a
//! read-only projection definition and is deliberately a different type from a
//! `BacklogSource`, so registering a view can never make it an editable
//! source.

use std::fmt;

use hodei_hrn::Hrn;

use crate::work_item::HRN_SERVICE;

/// HRN resource type for projects.
pub const HRN_PROJECT_TYPE: &str = "Project";

/// HRN resource type for backlog (task) sources.
pub const HRN_BACKLOG_SOURCE_TYPE: &str = "BacklogSource";

/// HRN resource type for code-repository bindings.
pub const HRN_REPOSITORY_TYPE: &str = "Repository";

/// HRN resource type for board views.
pub const HRN_BOARD_VIEW_TYPE: &str = "BoardView";

/// Validation errors for registry value objects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    /// An identifier or name is empty or does not match its contract.
    InvalidIdentifier(&'static str),
    /// A canonical location is empty or contains whitespace/control characters.
    InvalidLocation,
    /// The resulting HRN is not valid under the `hodei-hrn` contract.
    InvalidHrn,
    /// A project lists the same repository binding more than once.
    DuplicateRepository,
    /// A resource does not belong to the account being registered.
    AccountMismatch,
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIdentifier(field) => write!(f, "invalid {field}"),
            Self::InvalidLocation => f.write_str("invalid canonical location"),
            Self::InvalidHrn => f.write_str("invalid HRN"),
            Self::DuplicateRepository => f.write_str("duplicate repository binding"),
            Self::AccountMismatch => f.write_str("resource belongs to another account"),
        }
    }
}

impl std::error::Error for RegistryError {}

/// Stable identifier of a task source inside its account.
///
/// The identifier is opaque to clients and independent from display names and
/// filesystem paths; it is the path segment of the source HRN.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SourceId(String);

impl SourceId {
    /// Creates a stable source identifier.
    ///
    /// It must start with an ASCII alphanumeric and contain only ASCII
    /// alphanumerics, `_`, `-` or `.` (at most 128 bytes).
    pub fn new(value: impl Into<String>) -> Result<Self, RegistryError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= 128
            && value.is_ascii()
            && value
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric())
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        if !valid {
            return Err(RegistryError::InvalidIdentifier("sourceId"));
        }
        Ok(Self(value))
    }

    /// Returns the identifier as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for SourceId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Canonical location of a source or repository binding.
///
/// The value is stored verbatim; callers supply an already canonical
/// location (for example `git+https://host/org/repo.git#backlog`). It cannot
/// be empty, contain whitespace or control characters, or exceed 1024 bytes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CanonicalLocation(String);

impl CanonicalLocation {
    /// Creates a canonical location.
    pub fn new(value: impl Into<String>) -> Result<Self, RegistryError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 1024
            || value
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(RegistryError::InvalidLocation);
        }
        Ok(Self(value))
    }

    /// Returns the canonical location.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CanonicalLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for CanonicalLocation {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Who owns the canonical content of a task source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuthorityMode {
    /// Boards' own Home Repo owns the canonical tasks; edits flow back there.
    Owner,
    /// Another system owns the canonical content; Boards only references it.
    Federated,
}

impl fmt::Display for AuthorityMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Owner => f.write_str("owner"),
            Self::Federated => f.write_str("federated"),
        }
    }
}

/// Operations a source allows through Boards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SourceCapabilities {
    read: bool,
    write: bool,
}

impl SourceCapabilities {
    /// Creates a capability set. Reading must be available for a source.
    #[must_use]
    pub const fn new(read: bool, write: bool) -> Self {
        Self { read, write }
    }

    /// Read-only capabilities (for views and federated sources).
    #[must_use]
    pub const fn read_only() -> Self {
        Self {
            read: true,
            write: false,
        }
    }

    /// Read and write capabilities for an owned canonical source.
    #[must_use]
    pub const fn read_write() -> Self {
        Self {
            read: true,
            write: true,
        }
    }

    /// Whether reads are available.
    #[must_use]
    pub const fn can_read(self) -> bool {
        self.read
    }

    /// Whether writes are available.
    #[must_use]
    pub const fn can_write(self) -> bool {
        self.write
    }

    /// Whether the source accepts edits through Boards.
    #[must_use]
    pub const fn is_editable(self) -> bool {
        self.write
    }
}

/// Registered task source with stable identity and authority metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BacklogSource {
    source_id: SourceId,
    hrn: Hrn,
    canonical_location: CanonicalLocation,
    authority_mode: AuthorityMode,
    capabilities: SourceCapabilities,
}

impl BacklogSource {
    /// Registers a source inside `account`.
    ///
    /// `source_id` is the stable HRN path segment; `account` comes from the
    /// verified principal in the calling use case, never from the client.
    pub fn new(
        partition: &str,
        region: &str,
        account: &str,
        source_id: SourceId,
        canonical_location: CanonicalLocation,
        authority_mode: AuthorityMode,
        capabilities: SourceCapabilities,
    ) -> Result<Self, RegistryError> {
        if !capabilities.can_read() {
            return Err(RegistryError::InvalidIdentifier("capabilities"));
        }
        let hrn = Hrn::new(
            partition,
            HRN_SERVICE,
            region,
            account,
            HRN_BACKLOG_SOURCE_TYPE,
            source_id.as_str(),
        )
        .map_err(|_| RegistryError::InvalidHrn)?;
        Ok(Self {
            source_id,
            hrn,
            canonical_location,
            authority_mode,
            capabilities,
        })
    }

    /// Returns the stable source identifier.
    #[must_use]
    pub fn source_id(&self) -> &SourceId {
        &self.source_id
    }

    /// Returns the canonical source HRN.
    #[must_use]
    pub fn hrn(&self) -> &Hrn {
        &self.hrn
    }

    /// Returns the verified account owning the source.
    #[must_use]
    pub fn account(&self) -> &str {
        self.hrn.account()
    }

    /// Returns the canonical location.
    #[must_use]
    pub fn canonical_location(&self) -> &CanonicalLocation {
        &self.canonical_location
    }

    /// Returns the authority mode.
    #[must_use]
    pub fn authority_mode(&self) -> AuthorityMode {
        self.authority_mode
    }

    /// Returns the available capabilities.
    #[must_use]
    pub fn capabilities(&self) -> SourceCapabilities {
        self.capabilities
    }

    /// Whether edits through Boards are available.
    #[must_use]
    pub fn is_editable(&self) -> bool {
        self.capabilities.is_editable()
    }
}

/// Binding from a project to a code repository.
///
/// The binding is not a task authority: it never owns or duplicates tasks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryBinding {
    hrn: Hrn,
    canonical_url: CanonicalLocation,
}

impl RepositoryBinding {
    /// Creates a repository binding inside `account`.
    pub fn new(
        partition: &str,
        region: &str,
        account: &str,
        repository_path: &str,
        canonical_url: CanonicalLocation,
    ) -> Result<Self, RegistryError> {
        let hrn = Hrn::new(
            partition,
            HRN_SERVICE,
            region,
            account,
            HRN_REPOSITORY_TYPE,
            repository_path,
        )
        .map_err(|_| RegistryError::InvalidHrn)?;
        Ok(Self { hrn, canonical_url })
    }

    /// Returns the binding HRN.
    #[must_use]
    pub fn hrn(&self) -> &Hrn {
        &self.hrn
    }

    /// Returns the account of the binding.
    #[must_use]
    pub fn account(&self) -> &str {
        self.hrn.account()
    }

    /// Returns the canonical repository URL.
    #[must_use]
    pub fn canonical_url(&self) -> &CanonicalLocation {
        &self.canonical_url
    }
}

/// Project linking one owning task source and zero or more code repositories.
///
/// A project never requires a repository and never owns a second task source:
/// registering repositories only adds bindings, so files and tasks are not
/// duplicated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    hrn: Hrn,
    name: String,
    owner_source: SourceId,
    repositories: Vec<RepositoryBinding>,
}

impl Project {
    /// Creates a project inside `account` with its owning source and bindings.
    pub fn new(
        partition: &str,
        region: &str,
        account: &str,
        project_path: &str,
        name: impl Into<String>,
        owner_source: SourceId,
        repositories: Vec<RepositoryBinding>,
    ) -> Result<Self, RegistryError> {
        let name = name.into();
        if name.trim().is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
            return Err(RegistryError::InvalidIdentifier("project name"));
        }
        let hrn = Hrn::new(
            partition,
            HRN_SERVICE,
            region,
            account,
            HRN_PROJECT_TYPE,
            project_path,
        )
        .map_err(|_| RegistryError::InvalidHrn)?;

        let mut seen = std::collections::BTreeSet::new();
        for repository in &repositories {
            if repository.account() != account {
                return Err(RegistryError::AccountMismatch);
            }
            if repository.hrn().service() != HRN_SERVICE
                || repository.hrn().resource_type() != HRN_REPOSITORY_TYPE
            {
                return Err(RegistryError::InvalidIdentifier("repository binding"));
            }
            if !seen.insert(repository.hrn().canonical()) {
                return Err(RegistryError::DuplicateRepository);
            }
        }

        Ok(Self {
            hrn,
            name,
            owner_source,
            repositories,
        })
    }

    /// Returns the canonical project HRN.
    #[must_use]
    pub fn hrn(&self) -> &Hrn {
        &self.hrn
    }

    /// Returns the verified account owning the project.
    #[must_use]
    pub fn account(&self) -> &str {
        self.hrn.account()
    }

    /// Returns the display name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the stable identifier of the owning task source.
    #[must_use]
    pub fn owner_source(&self) -> &SourceId {
        &self.owner_source
    }

    /// Returns the code-repository bindings.
    #[must_use]
    pub fn repositories(&self) -> &[RepositoryBinding] {
        &self.repositories
    }
}

/// Authorized query definition over work belonging to a project.
///
/// A view is always read-only: it carries no write capability and is stored in
/// a separate registry collection from `BacklogSource`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoardView {
    hrn: Hrn,
    name: String,
    project_hrn: Hrn,
    source_id: SourceId,
}

impl BoardView {
    /// Creates a view over `project_hrn` reading `source_id`.
    pub fn new(
        partition: &str,
        region: &str,
        account: &str,
        view_path: &str,
        name: impl Into<String>,
        project_hrn: Hrn,
        source_id: SourceId,
    ) -> Result<Self, RegistryError> {
        let name = name.into();
        if name.trim().is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
            return Err(RegistryError::InvalidIdentifier("view name"));
        }
        if project_hrn.account() != account
            || project_hrn.service() != HRN_SERVICE
            || project_hrn.resource_type() != HRN_PROJECT_TYPE
        {
            return Err(RegistryError::AccountMismatch);
        }
        let hrn = Hrn::new(
            partition,
            HRN_SERVICE,
            region,
            account,
            HRN_BOARD_VIEW_TYPE,
            view_path,
        )
        .map_err(|_| RegistryError::InvalidHrn)?;
        Ok(Self {
            hrn,
            name,
            project_hrn,
            source_id,
        })
    }

    /// Returns the canonical view HRN.
    #[must_use]
    pub fn hrn(&self) -> &Hrn {
        &self.hrn
    }

    /// Returns the account owning the view.
    #[must_use]
    pub fn account(&self) -> &str {
        self.hrn.account()
    }

    /// Returns the display name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the project this view reads from.
    #[must_use]
    pub fn project_hrn(&self) -> &Hrn {
        &self.project_hrn
    }

    /// Returns the source this view reads from.
    #[must_use]
    pub fn source_id(&self) -> &SourceId {
        &self.source_id
    }

    /// Views are always read-only.
    #[must_use]
    pub const fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities::read_only()
    }

    /// A view is never an editable source.
    #[must_use]
    pub const fn is_editable(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_id_and_location_validation() {
        assert!(SourceId::new("home-repo-hdb").is_ok());
        assert!(SourceId::new("-bad").is_err());
        assert!(SourceId::new("with space").is_err());
        assert!(CanonicalLocation::new("git+https://host/home.git#backlog").is_ok());
        assert!(CanonicalLocation::new("has space").is_err());
        assert!(CanonicalLocation::new("").is_err());
    }

    #[test]
    fn project_allows_multiple_repositories_and_rejects_duplicates() {
        let source = SourceId::new("home-repo-hdb").expect("source id");
        let location =
            CanonicalLocation::new("git+https://host/home.git#backlog").expect("location");
        let repo_a = RepositoryBinding::new(
            "hodei",
            "global",
            "acme",
            "hodei-boards",
            CanonicalLocation::new("https://host/acme/boards.git").expect("url"),
        )
        .expect("repo");
        let repo_b = RepositoryBinding::new(
            "hodei",
            "global",
            "acme",
            "hodei-home",
            CanonicalLocation::new("https://host/acme/home.git").expect("url"),
        )
        .expect("repo");
        let project = Project::new(
            "hodei",
            "global",
            "acme",
            "HDB",
            "Hodei Boards",
            source,
            vec![repo_a.clone(), repo_b],
        )
        .expect("project");
        assert_eq!(project.repositories().len(), 2);
        assert_eq!(project.account(), "acme");

        assert_eq!(
            Project::new(
                "hodei",
                "global",
                "acme",
                "HDB",
                "Hodei Boards",
                SourceId::new("home-repo-hdb").expect("source id"),
                vec![repo_a.clone(), repo_a],
            ),
            Err(RegistryError::DuplicateRepository)
        );

        let _ = location;
    }

    #[test]
    fn view_is_read_only_and_bound_to_same_account() {
        let project = Hrn::new("hodei", "boards", "global", "acme", "Project", "HDB")
            .expect("project hrn");
        let view = BoardView::new(
            "hodei",
            "global",
            "acme",
            "main-board",
            "Main Board",
            project,
            SourceId::new("home-repo-hdb").expect("source id"),
        )
        .expect("view");
        assert!(view.capabilities().can_read());
        assert!(!view.capabilities().can_write());
        assert!(!view.is_editable());

        let foreign_project = Hrn::new("hodei", "boards", "global", "other", "Project", "HDB")
            .expect("project hrn");
        assert_eq!(
            BoardView::new(
                "hodei",
                "global",
                "acme",
                "main-board",
                "Main Board",
                foreign_project,
                SourceId::new("home-repo-hdb").expect("source id"),
            ),
            Err(RegistryError::AccountMismatch)
        );
    }
}
