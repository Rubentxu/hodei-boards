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
    /// The same repository identity is already registered with a
    /// different canonical URL.
    RepositoryConflict,
    /// The same repository URL is already bound under another identity.
    RepositoryUrlConflict,
    /// No binding with the requested identity is registered.
    RepositoryNotFound,
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIdentifier(field) => write!(f, "invalid {field}"),
            Self::InvalidLocation => f.write_str("invalid canonical location"),
            Self::InvalidHrn => f.write_str("invalid HRN"),
            Self::DuplicateRepository => f.write_str("duplicate repository binding"),
            Self::AccountMismatch => f.write_str("resource belongs to another account"),
            Self::RepositoryConflict => {
                f.write_str("repository identity already registered with another URL")
            }
            Self::RepositoryUrlConflict => {
                f.write_str("repository URL already bound under another identity")
            }
            Self::RepositoryNotFound => f.write_str("repository binding not found"),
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

/// Best-effort canonical form of a repository URL for identity
/// comparison: scheme and user dropped, scp-like syntax folded to
/// `host/path`, host lowercased, port and trailing `.git` or `/`
/// removed. This is an identity heuristic, never a security proof.
#[must_use]
pub fn canonical_repository_identity(raw: &str) -> String {
    let mut value = raw.trim().to_string();
    while value.ends_with('/') {
        value.pop();
    }
    if let Some(stripped) = value.strip_suffix(".git") {
        value = stripped.trim_end_matches('/').to_string();
    }
    // scp-like syntax: user@host:path (only outside a scheme URL, so a
    // port in ssh://user@host:port/path is not mistaken for the path).
    if let Some(at) = value.find('@') {
        if !value[..at].contains("://") && !value[..at].contains('/') {
            let rest = &value[at + 1..];
            if let Some((host, path)) = rest.split_once(':') {
                value = format!("{host}/{path}");
            }
        }
    }
    if let Some(scheme_end) = value.find("://") {
        value = value[scheme_end + 3..].to_string();
    }
    if let Some(at) = value.find('@') {
        let before = &value[..at];
        if !before.contains('/') {
            value = value[at + 1..].to_string();
        }
    }
    let (host, path) = match value.split_once('/') {
        Some((host, path)) => (host.to_string(), Some(path.to_string())),
        None => (value.clone(), None),
    };
    let host = match host.split_once(':') {
        Some((name, port)) if !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            name.to_string()
        }
        _ => host,
    };
    let host = host.to_lowercase();
    match path {
        Some(path) => format!("{host}/{path}"),
        None => host,
    }
}

/// Whether two repository spellings denote the same stable identity.
#[must_use]
pub fn same_repository_identity(first: &str, second: &str) -> bool {
    canonical_repository_identity(first) == canonical_repository_identity(second)
        || repository_identity_matches(first, &[second.to_string()])
        || repository_identity_matches(second, &[first.to_string()])
}

/// Contrasts a declared repository identity with observed remotes.
///
/// The declared identity is either a full repository URL
/// (`https://github.com/org/mono.git`, `git@github.com:org/mono.git`)
/// or a path identity (`org/mono`). Both sides are canonicalized with
/// [`canonical_repository_identity`]. A match needs canonical equality,
/// or — for path identities containing a `/` — a remote ending with
/// `/` plus the declared path on a segment boundary (so `org/mono`
/// matches `example.invalid/org/mono` but never
/// `example.invalid/fork/mono`). A single-segment name can only match
/// by exact equality, never by suffix. Returns `false` when there are
/// no remotes: identity with nothing to contrast against is a
/// mismatch, never a neutral outcome.
#[must_use]
pub fn repository_identity_matches(declared: &str, remotes: &[String]) -> bool {
    let declared_canonical = canonical_repository_identity(declared);
    remotes.iter().any(|remote| {
        let remote_canonical = canonical_repository_identity(remote);
        remote_canonical == declared_canonical
            || (declared_canonical.contains('/')
                && remote_canonical.ends_with(&format!("/{declared_canonical}")))
    })
}

/// Whether a registered binding matches any observed remote by stable
/// identity.
#[must_use]
pub fn binding_matches_remotes(binding: &RepositoryBinding, remotes: &[String]) -> bool {
    repository_identity_matches(binding.canonical_url().as_str(), remotes)
}

/// Clone URL derived from a canonical location: the `git+` scheme
/// prefix and any `#fragment` are dropped, everything else is kept
/// verbatim.
#[must_use]
pub fn clone_url(canonical_location: &str) -> String {
    let without_prefix = canonical_location
        .strip_prefix("git+")
        .unwrap_or(canonical_location);
    match without_prefix.split_once('#') {
        Some((url, _fragment)) => url.to_string(),
        None => without_prefix.to_string(),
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

/// One observed local checkout, as pure data reported by an adapter.
///
/// `path` is a display hint only; identity comes from `remotes`
/// contrasted by stable canonical identity. `common_dir` names the
/// clone shared by linked worktrees when the adapter could resolve
/// it, and stays `None` outside a Git work tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedCheckout {
    /// Local path of the checkout, as reported by the adapter.
    pub path: String,
    /// Configured remote URLs of the checkout.
    pub remotes: Vec<String>,
    /// Clone-wide Git directory shared by linked worktrees, when known.
    pub common_dir: Option<String>,
}

impl ObservedCheckout {
    /// Builds an observed checkout from adapter-reported facts.
    #[must_use]
    pub fn new(path: impl Into<String>, remotes: Vec<String>, common_dir: Option<String>) -> Self {
        Self {
            path: path.into(),
            remotes,
            common_dir,
        }
    }
}

/// How one observed checkout relates to the registered bindings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewClassification {
    /// The checkout is the only local match for this registered
    /// binding: it is already present and can be attached idempotently.
    AlreadyPresent {
        /// HRN of the matched binding.
        binding_hrn: Hrn,
    },
    /// The checkout cannot be attached without guessing: it matches
    /// several bindings, or several local checkouts match the same
    /// binding. Both sides of the competition are named.
    Ambiguous {
        /// HRNs of the competing bindings.
        binding_hrns: Vec<Hrn>,
        /// Local paths competing for the binding(s).
        locals: Vec<String>,
    },
    /// The checkout has remotes but matches no registered binding.
    Unmatched,
    /// The checkout has no remotes, so no stable identity can be
    /// established; it is never guessed into a binding.
    Unidentifiable,
}

/// One preview entry: an observed checkout and its classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewEntry {
    /// Local path of the observed checkout.
    pub path: String,
    /// How the checkout relates to the registered bindings.
    pub classification: PreviewClassification,
}

/// Preview of attaching observed checkouts to registered bindings.
///
/// Entries keep the observed order; identification is by stable
/// canonical repository identity, never by directory name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveryPreview {
    /// One entry per observed checkout, in observed order.
    pub entries: Vec<PreviewEntry>,
}

impl DiscoveryPreview {
    /// Entries already present with no ambiguity.
    #[must_use]
    pub fn already_present(&self) -> impl Iterator<Item = &PreviewEntry> {
        self.entries.iter().filter(|entry| {
            matches!(
                entry.classification,
                PreviewClassification::AlreadyPresent { .. }
            )
        })
    }

    /// Entries needing a human decision before attaching.
    #[must_use]
    pub fn ambiguous(&self) -> impl Iterator<Item = &PreviewEntry> {
        self.entries.iter().filter(|entry| {
            matches!(
                entry.classification,
                PreviewClassification::Ambiguous { .. }
            )
        })
    }

    /// Whether any entry is ambiguous.
    #[must_use]
    pub fn has_ambiguity(&self) -> bool {
        self.entries.iter().any(|entry| {
            matches!(
                entry.classification,
                PreviewClassification::Ambiguous { .. }
            )
        })
    }
}

/// Classifies observed checkouts against registered bindings.
///
/// A checkout matches a binding when any of its remotes matches the
/// binding URL by [`repository_identity_matches`]. A checkout with no
/// remotes is [`PreviewClassification::Unidentifiable`]. Matching more
/// than one binding, or sharing a binding with another local
/// checkout, is [`PreviewClassification::Ambiguous`] with both sides
/// named, so the preview never silently picks one.
#[must_use]
pub fn preview_discoveries(
    registered: &[RepositoryBinding],
    observed: &[ObservedCheckout],
) -> DiscoveryPreview {
    let mut matched_bindings: Vec<Vec<Hrn>> = Vec::with_capacity(observed.len());
    for checkout in observed {
        let mut matches = Vec::new();
        for binding in registered {
            if binding_matches_remotes(binding, &checkout.remotes)
                && !matches.contains(binding.hrn())
            {
                matches.push(binding.hrn().clone());
            }
        }
        matched_bindings.push(matches);
    }
    let mut entries = Vec::with_capacity(observed.len());
    for (index, checkout) in observed.iter().enumerate() {
        let classification = if checkout.remotes.is_empty() {
            PreviewClassification::Unidentifiable
        } else {
            let matches = &matched_bindings[index];
            match matches.as_slice() {
                [] => PreviewClassification::Unmatched,
                [only] => {
                    let locals: Vec<String> = observed
                        .iter()
                        .zip(matched_bindings.iter())
                        .filter(|(_, other_matches)| other_matches.contains(only))
                        .map(|(other, _)| other.path.clone())
                        .collect();
                    if locals.len() == 1 {
                        PreviewClassification::AlreadyPresent {
                            binding_hrn: only.clone(),
                        }
                    } else {
                        PreviewClassification::Ambiguous {
                            binding_hrns: vec![only.clone()],
                            locals,
                        }
                    }
                }
                _ => PreviewClassification::Ambiguous {
                    binding_hrns: matches.clone(),
                    locals: vec![checkout.path.clone()],
                },
            }
        };
        entries.push(PreviewEntry {
            path: checkout.path.clone(),
            classification,
        });
    }
    DiscoveryPreview { entries }
}

/// State of a clone target, as reported by an adapter through Git
/// probes. The adapter classifies; the plan stays pure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetState {
    /// Nothing exists at the target.
    Absent,
    /// An empty directory exists at the target.
    EmptyDirectory,
    /// A complete Git clone of the requested repository is present.
    MatchingClone,
    /// A Git checkout of the requested repository is present but its
    /// checkout is incomplete (for example an interrupted clone).
    PartialMatchingClone,
    /// A non-empty tree that is not a clone of the requested
    /// repository occupies the target.
    ForeignNonEmpty,
}

/// Action planned for a clone target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloneAction {
    /// Clone the requested repository fresh (into a staging tree the
    /// adapter publishes only on success).
    CloneFresh,
    /// The requested repository is already cloned; download nothing.
    AlreadyPresent,
    /// Complete the partial checkout in place, preserving local work.
    ResumeInPlace,
    /// Refuse: the target holds a local tree that must not be
    /// overwritten.
    RefuseNonEmpty,
}

/// Plans a selective clone from the observed target state.
///
/// Only the requested repository is ever planned: other bindings of
/// the project play no role here, and no other structure is created.
#[must_use]
pub const fn plan_clone(state: TargetState) -> CloneAction {
    match state {
        TargetState::Absent | TargetState::EmptyDirectory => CloneAction::CloneFresh,
        TargetState::MatchingClone => CloneAction::AlreadyPresent,
        TargetState::PartialMatchingClone => CloneAction::ResumeInPlace,
        TargetState::ForeignNonEmpty => CloneAction::RefuseNonEmpty,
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
        let project =
            Hrn::new("hodei", "boards", "global", "acme", "Project", "HDB").expect("project hrn");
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

        let foreign_project =
            Hrn::new("hodei", "boards", "global", "other", "Project", "HDB").expect("project hrn");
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

    fn binding(path: &str, url: &str) -> RepositoryBinding {
        RepositoryBinding::new(
            "hodei",
            "global",
            "acme",
            path,
            CanonicalLocation::new(url).expect("url"),
        )
        .expect("binding")
    }

    fn project_with(bindings: Vec<RepositoryBinding>) -> Project {
        Project::new(
            "hodei",
            "global",
            "acme",
            "HDB",
            "Hodei Boards",
            SourceId::new("home-repo-hdb").expect("source id"),
            bindings,
        )
        .expect("project")
    }

    #[test]
    fn canonical_identity_folds_spellings_of_the_same_remote() {
        let expected = "github.com/org/repo";
        for spelling in [
            "https://github.com/org/repo.git",
            "https://github.com/org/repo/",
            "git@github.com:org/repo.git",
            "ssh://git@github.com/org/repo",
            "ssh://git@github.com:22/org/repo.git",
            "HTTPS://GitHub.COM/org/repo",
        ] {
            assert_eq!(
                canonical_repository_identity(spelling),
                expected,
                "{spelling}"
            );
        }
        assert_ne!(
            canonical_repository_identity("https://github.com/fork/repo.git"),
            expected
        );
        assert_eq!(
            canonical_repository_identity("/srv/repos/org/repo.git"),
            "/srv/repos/org/repo",
        );
        // Path identities match on a segment boundary, never for forks.
        assert!(repository_identity_matches(
            "org/repo",
            &["https://example.invalid/org/repo.git".to_string()]
        ));
        assert!(!repository_identity_matches(
            "org/repo",
            &["https://example.invalid/fork/repo.git".to_string()]
        ));
        assert!(!repository_identity_matches("org/repo", &[]));
        assert_eq!(
            clone_url("git+https://host/org/repo.git#backlog"),
            "https://host/org/repo.git"
        );
        assert_eq!(
            clone_url("https://host/org/repo.git"),
            "https://host/org/repo.git"
        );
    }

    #[test]
    fn preview_identifies_present_repos_and_names_ambiguities() {
        let boards = binding("hodei-boards", "https://github.com/acme/boards.git");
        let home = binding("hodei-boards-home", "https://github.com/acme/home.git");
        let registered = vec![boards, home];
        let observed = vec![
            ObservedCheckout::new(
                "/work/boards-copy",
                vec!["git@github.com:acme/boards.git".to_string()],
                None,
            ),
            ObservedCheckout::new(
                "/work/home",
                vec!["https://github.com/acme/home.git".to_string()],
                None,
            ),
            ObservedCheckout::new(
                "/work/boards-again",
                vec!["https://github.com/acme/boards.git".to_string()],
                None,
            ),
            ObservedCheckout::new(
                "/work/other",
                vec!["https://github.com/acme/other.git".to_string()],
                None,
            ),
            ObservedCheckout::new("/work/plain", vec![], None),
        ];
        let preview = preview_discoveries(&registered, &observed);
        // Two locals compete for the boards binding: ambiguous, both named.
        assert!(matches!(
            preview.entries[0].classification,
            PreviewClassification::Ambiguous { .. }
        ));
        if let PreviewClassification::Ambiguous {
            binding_hrns,
            locals,
        } = &preview.entries[0].classification
        {
            assert_eq!(binding_hrns.len(), 1);
            assert_eq!(
                locals,
                &[
                    "/work/boards-copy".to_string(),
                    "/work/boards-again".to_string()
                ]
            );
        }
        assert!(matches!(
            preview.entries[1].classification,
            PreviewClassification::AlreadyPresent { .. }
        ));
        assert_eq!(
            preview.entries[3].classification,
            PreviewClassification::Unmatched
        );
        assert_eq!(
            preview.entries[4].classification,
            PreviewClassification::Unidentifiable
        );
        assert!(preview.has_ambiguity());
        assert_eq!(preview.already_present().count(), 1);
        assert_eq!(preview.ambiguous().count(), 2);

        // One checkout matching two bindings is ambiguous as well.
        let both = preview_discoveries(
            &registered,
            &[ObservedCheckout::new(
                "/work/both",
                vec![
                    "https://github.com/acme/boards.git".to_string(),
                    "https://github.com/acme/home.git".to_string(),
                ],
                None,
            )],
        );
        if let PreviewClassification::Ambiguous { binding_hrns, .. } =
            &both.entries[0].classification
        {
            assert_eq!(binding_hrns.len(), 2);
        } else {
            panic!("expected ambiguous preview");
        }
    }

    #[test]
    fn attach_is_idempotent_and_conflicts_are_typed() {
        let boards = binding("hodei-boards", "https://github.com/acme/boards.git");
        let project = project_with(vec![]);
        let (attached, outcome) = project.with_repository(boards.clone()).expect("attach");
        assert_eq!(outcome, AttachOutcome::Attached);
        assert_eq!(attached.repositories().len(), 1);

        // Repeating the attach, even with another spelling of the same
        // remote, keeps exactly one binding.
        let (again, outcome) = attached
            .with_repository(binding("hodei-boards", "https://github.com/acme/boards"))
            .expect("attach again");
        assert_eq!(outcome, AttachOutcome::AlreadyAttached);
        assert_eq!(again, attached);

        // Same identity, different repository: conflict, no rewrite.
        assert_eq!(
            attached.with_repository(binding("hodei-boards", "https://github.com/acme/other.git",)),
            Err(RegistryError::RepositoryConflict)
        );
        // Same repository under a different identity: conflict.
        assert_eq!(
            attached.with_repository(binding("boards-copy", "https://github.com/acme/boards.git",)),
            Err(RegistryError::RepositoryUrlConflict)
        );
    }

    #[test]
    fn detach_removes_only_the_named_binding() {
        let boards = binding("hodei-boards", "https://github.com/acme/boards.git");
        let home = binding("hodei-boards-home", "https://github.com/acme/home.git");
        let project = project_with(vec![boards.clone(), home.clone()]);
        let detached = project.without_repository(home.hrn()).expect("detach");
        assert_eq!(detached.repositories(), [boards.clone()].as_slice());
        // Detaching again reports the absence instead of succeeding silently.
        assert_eq!(
            detached.without_repository(home.hrn()),
            Err(RegistryError::RepositoryNotFound)
        );
        let foreign_binding = RepositoryBinding::new(
            "hodei",
            "global",
            "other",
            "x",
            CanonicalLocation::new("https://github.com/acme/x.git").expect("url"),
        )
        .expect("foreign");
        assert_eq!(
            project.without_repository(foreign_binding.hrn()),
            Err(RegistryError::AccountMismatch)
        );
    }

    #[test]
    fn clone_plan_never_overwrites_foreign_trees() {
        assert_eq!(plan_clone(TargetState::Absent), CloneAction::CloneFresh);
        assert_eq!(
            plan_clone(TargetState::EmptyDirectory),
            CloneAction::CloneFresh
        );
        assert_eq!(
            plan_clone(TargetState::MatchingClone),
            CloneAction::AlreadyPresent
        );
        assert_eq!(
            plan_clone(TargetState::PartialMatchingClone),
            CloneAction::ResumeInPlace
        );
        assert_eq!(
            plan_clone(TargetState::ForeignNonEmpty),
            CloneAction::RefuseNonEmpty
        );
    }

    #[test]
    fn two_matching_remotes_never_pick_an_implicit_destination() {
        let boards = binding("hodei-boards", "https://github.com/acme/boards.git");
        let home = binding("hodei-boards-home", "https://github.com/acme/home.git");
        let registered = vec![boards.clone(), home.clone()];

        // Two remotes that coincide with each other (two spellings of
        // the same repository) converge on the single binding.
        let coinciding = preview_discoveries(
            &registered,
            &[ObservedCheckout::new(
                "/work/mixed",
                vec![
                    "git@github.com:acme/boards.git".to_string(),
                    "https://github.com/acme/boards".to_string(),
                ],
                None,
            )],
        );
        assert_eq!(
            coinciding.entries[0].classification,
            PreviewClassification::AlreadyPresent {
                binding_hrn: boards.hrn().clone(),
            }
        );

        // Two remotes matching two different bindings: the preview
        // names both competing bindings instead of silently keeping
        // the first match, whatever the remote order is.
        for remotes in [
            vec![
                "https://github.com/acme/boards.git".to_string(),
                "https://github.com/acme/home.git".to_string(),
            ],
            vec![
                "https://github.com/acme/home.git".to_string(),
                "https://github.com/acme/boards.git".to_string(),
            ],
        ] {
            let preview = preview_discoveries(
                &registered,
                &[ObservedCheckout::new("/work/mixed", remotes, None)],
            );
            assert_eq!(preview.already_present().count(), 0);
            assert!(preview.has_ambiguity());
            assert_eq!(
                preview.entries[0].classification,
                PreviewClassification::Ambiguous {
                    binding_hrns: vec![boards.hrn().clone(), home.hrn().clone()],
                    locals: vec!["/work/mixed".to_string()],
                }
            );
        }

        // The clone plan derived afterwards still refuses to
        // overwrite a foreign tree at the target.
        assert_eq!(
            plan_clone(TargetState::ForeignNonEmpty),
            CloneAction::RefuseNonEmpty
        );
    }
}
