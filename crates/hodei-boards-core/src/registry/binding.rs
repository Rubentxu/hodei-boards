//! Registry identity and bindings (HDB-195): sources, projects,
//! repository bindings and views, plus the attach/detach list
//! transitions. No remote matching or clone plan lives here;
//! the attach rule contrasts URLs through
//! [`super::remote_match::same_repository_identity`].

use std::fmt;

use hodei_hrn::Hrn;

use super::remote_match::same_repository_identity;
use super::RegistryError;
use crate::work_item::HRN_SERVICE;

/// HRN resource type for projects.
pub const HRN_PROJECT_TYPE: &str = "Project";

/// HRN resource type for backlog (task) sources.
pub const HRN_BACKLOG_SOURCE_TYPE: &str = "BacklogSource";

/// HRN resource type for code-repository bindings.
pub const HRN_REPOSITORY_TYPE: &str = "Repository";

/// HRN resource type for board views.
pub const HRN_BOARD_VIEW_TYPE: &str = "BoardView";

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
            || value.chars().any(|c| c.is_control() || c.is_whitespace())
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

    /// Returns a copy with `binding` attached, or the copy unchanged
    /// when the same identity and URL are already attached.
    ///
    /// Attaching is idempotent: repeating it never duplicates the
    /// binding. The same identity with a different repository URL, or
    /// the same repository URL under a different identity, is a typed
    /// conflict instead of a silent rewrite.
    pub fn with_repository(
        &self,
        binding: RepositoryBinding,
    ) -> Result<(Project, AttachOutcome), RegistryError> {
        if binding.account() != self.account() {
            return Err(RegistryError::AccountMismatch);
        }
        if binding.hrn().service() != HRN_SERVICE
            || binding.hrn().resource_type() != HRN_REPOSITORY_TYPE
        {
            return Err(RegistryError::InvalidIdentifier("repository binding"));
        }
        let (repositories, outcome) = attach_to_bindings(&self.repositories, binding)?;
        Ok((
            Self {
                hrn: self.hrn.clone(),
                name: self.name.clone(),
                owner_source: self.owner_source.clone(),
                repositories,
            },
            outcome,
        ))
    }

    /// Returns a copy without the binding identified by `binding_hrn`.
    ///
    /// Detaching is a pure registry transition: it never touches a
    /// checkout, a file, or Git data on disk. A binding from another
    /// account is an account mismatch; an absent binding is not found.
    pub fn without_repository(&self, binding_hrn: &Hrn) -> Result<Project, RegistryError> {
        if binding_hrn.account() != self.account() {
            return Err(RegistryError::AccountMismatch);
        }
        let repositories = detach_from_bindings(&self.repositories, binding_hrn)?;
        Ok(Self {
            hrn: self.hrn.clone(),
            name: self.name.clone(),
            owner_source: self.owner_source.clone(),
            repositories,
        })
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

/// Outcome of attaching a repository binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttachOutcome {
    /// The binding was newly attached.
    Attached,
    /// The same identity and repository URL were already attached; the
    /// list is unchanged and nothing was duplicated.
    AlreadyAttached,
}

/// Attaches `binding` to a binding list following the registry rules.
///
/// The same HRN with an identity-equal URL is an idempotent no-op
/// ([`AttachOutcome::AlreadyAttached`], keeping the originally stored
/// spelling). The same HRN with a different repository is
/// [`RegistryError::RepositoryConflict`]; the same repository under a
/// different HRN is [`RegistryError::RepositoryUrlConflict`].
pub fn attach_to_bindings(
    bindings: &[RepositoryBinding],
    binding: RepositoryBinding,
) -> Result<(Vec<RepositoryBinding>, AttachOutcome), RegistryError> {
    for existing in bindings {
        if existing.account() != binding.account() {
            return Err(RegistryError::AccountMismatch);
        }
        if existing.hrn() == binding.hrn() {
            return if same_repository_identity(
                existing.canonical_url().as_str(),
                binding.canonical_url().as_str(),
            ) {
                Ok((bindings.to_vec(), AttachOutcome::AlreadyAttached))
            } else {
                Err(RegistryError::RepositoryConflict)
            };
        }
    }
    for existing in bindings {
        if same_repository_identity(
            existing.canonical_url().as_str(),
            binding.canonical_url().as_str(),
        ) {
            return Err(RegistryError::RepositoryUrlConflict);
        }
    }
    let mut next = bindings.to_vec();
    next.push(binding);
    Ok((next, AttachOutcome::Attached))
}

/// Detaches the binding identified by `binding_hrn` from a list.
///
/// This is a pure list transition: no checkout, file, or Git data is
/// touched. A binding from another account than the list is an
/// account mismatch; an absent binding is not found.
pub fn detach_from_bindings(
    bindings: &[RepositoryBinding],
    binding_hrn: &Hrn,
) -> Result<Vec<RepositoryBinding>, RegistryError> {
    if let Some(first) = bindings.first() {
        if first.account() != binding_hrn.account() {
            return Err(RegistryError::AccountMismatch);
        }
    }
    let position = bindings
        .iter()
        .position(|binding| binding.hrn() == binding_hrn)
        .ok_or(RegistryError::RepositoryNotFound)?;
    let mut next = bindings.to_vec();
    next.remove(position);
    Ok(next)
}
