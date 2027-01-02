//! Registry identity and bindings (HDB-195, HDB-381): sources,
//! projects, repository bindings, views, workspaces and project
//! groups, plus the attach/detach list transitions. No remote
//! matching or clone plan lives here; the attach rule contrasts
//! URLs through [`super::remote_match::same_repository_identity`].

use std::fmt;
use std::path::{Component, Path, PathBuf};

use hodei_hrn::Hrn;
use serde::{de, Deserialize, Deserializer, Serialize};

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

/// HRN resource type for workspaces (HDB-381).
pub const HRN_WORKSPACE_TYPE: &str = "Workspace";

/// HRN resource type for project groups (HDB-381).
pub const HRN_PROJECT_GROUP_TYPE: &str = "ProjectGroup";

/// Stable identifier of a task source inside its account.
///
/// The identifier is opaque to clients and independent from display names and
/// filesystem paths; it is the path segment of the source HRN.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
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

impl<'de> Deserialize<'de> for SourceId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(de::Error::custom)
    }
}

/// Canonical location of a source or repository binding.
///
/// The value is stored verbatim; callers supply an already canonical
/// location (for example `git+https://host/org/repo.git#backlog`). It cannot
/// be empty, contain whitespace or control characters, or exceed 1024 bytes.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct CanonicalLocation(String);

/// Marker substituted for URL userinfo in every portable export.
pub const REDACTED_USERINFO: &str = "<redacted>@";

/// Token inside [`REDACTED_USERINFO`]; it is never accepted as real
/// userinfo when a redacted export is rehydrated.
pub const REDACTED_USERINFO_TOKEN: &str = "<redacted>";

impl CanonicalLocation {
    /// Creates a canonical location.
    ///
    /// A URL whose authority carries the redacted-export placeholder
    /// ([`REDACTED_USERINFO_TOKEN`]) is refused: rehydrating an export
    /// must never turn the placeholder into a literal username. A
    /// scheme-less value carrying credential userinfo (`user:password@host`)
    /// is refused as well, because [`Self::redacted`] only inspects the
    /// authority after `://`; accepting it would publish the password
    /// verbatim in every export and rehydrate it unchanged. Scheme-less
    /// values without a password (for example the scp-like
    /// `git@host:org/repo.git`) stay accepted.
    pub fn new(value: impl Into<String>) -> Result<Self, RegistryError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 1024
            || value.chars().any(|c| c.is_control() || c.is_whitespace())
            || url_userinfo(&value)
                .is_some_and(|userinfo| userinfo.contains(REDACTED_USERINFO_TOKEN))
            || has_scheme_less_credential_userinfo(&value)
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

    /// Returns the location with URL userinfo replaced by
    /// [`REDACTED_USERINFO`], so an export never publishes credentials.
    ///
    /// Only the authority before the first `/` after `://` is
    /// inspected; locations without a scheme or without userinfo are
    /// returned unchanged. Scheme-less credential userinfo cannot hide
    /// here: [`Self::new`] refuses it at construction.
    #[must_use]
    pub fn redacted(&self) -> String {
        redact_url_userinfo(&self.0)
    }
}

/// Whether a scheme-less value carries credential userinfo in its
/// first segment (`user:password@host`, or the redacted placeholder).
/// The colon must precede the `@`, so scp-like `git@host:path` values
/// (colon after the host) are not credentials and stay accepted.
fn has_scheme_less_credential_userinfo(raw: &str) -> bool {
    if raw.contains("://") {
        return false;
    }
    let head = raw.split('/').next().unwrap_or(raw);
    match head.rsplit_once('@') {
        Some((userinfo, _host)) => {
            userinfo.contains(':') || userinfo.contains(REDACTED_USERINFO_TOKEN)
        }
        None => false,
    }
}

fn url_userinfo(raw: &str) -> Option<&str> {
    let scheme_end = raw.find("://")?;
    let authority_start = scheme_end + 3;
    let authority_end = raw[authority_start..]
        .find('/')
        .map(|index| authority_start + index)
        .unwrap_or(raw.len());
    let authority = &raw[authority_start..authority_end];
    let at = authority.rfind('@')?;
    Some(&authority[..at])
}

fn redact_url_userinfo(raw: &str) -> String {
    let Some(userinfo) = url_userinfo(raw) else {
        return raw.to_string();
    };
    let scheme_end = raw
        .find("://")
        .expect("userinfo implies a scheme separator");
    let authority_start = scheme_end + 3;
    let prefix_len = authority_start + userinfo.len();
    format!(
        "{}{}{}",
        &raw[..authority_start],
        REDACTED_USERINFO,
        &raw[prefix_len + 1..]
    )
}

impl fmt::Debug for CanonicalLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Same redaction as Serialize/Display: Debug output lands in
        // logs and error reports, so it must never print userinfo.
        f.debug_tuple("CanonicalLocation")
            .field(&self.redacted())
            .finish()
    }
}

impl fmt::Display for CanonicalLocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.redacted())
    }
}

impl AsRef<str> for CanonicalLocation {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Serialize for CanonicalLocation {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(&self.redacted())
    }
}

impl<'de> Deserialize<'de> for CanonicalLocation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(de::Error::custom)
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

/// Relative root or subdirectory of a repository.
///
/// A binding at the repository root has no subdirectory; a project
/// inside a monorepo carries the relative path from the repository
/// root to the project root. The value is always relative: an empty
/// value, an absolute path, a drive prefix, a backslash, a `.` or
/// `..` segment, an empty segment or more than 1024 bytes is refused
/// with [`RegistryError::InvalidPath`], so a subdirectory can never
/// escape the checkout root it is resolved under.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct RepositorySubdirectory(String);

impl RepositorySubdirectory {
    /// Creates a validated relative subdirectory.
    pub fn new(value: impl Into<String>) -> Result<Self, RegistryError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 1024
            || value
                .chars()
                .any(|ch| ch.is_control() || ch == '\\' || ch == ':')
            || value.starts_with('/')
        {
            return Err(RegistryError::InvalidPath);
        }
        if value
            .split('/')
            .any(|segment| segment.is_empty() || segment == "." || segment == "..")
        {
            return Err(RegistryError::InvalidPath);
        }
        Ok(Self(value))
    }

    /// Returns the normalized relative path with `/` separators.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RepositorySubdirectory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for RepositorySubdirectory {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for RepositorySubdirectory {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::new(value).map_err(de::Error::custom)
    }
}

/// Binding from a project to a code repository.
///
/// This is the portable half of the link: identity and canonical
/// repository URL travel between machines, and an optional
/// [`RepositorySubdirectory`] places the project inside a monorepo.
/// Local machine paths live in [`CheckoutBinding`] and are never part
/// of this type or of its serialized form.
///
/// The binding is not a task authority: it never owns or duplicates tasks.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct RepositoryBinding {
    hrn: Hrn,
    canonical_url: CanonicalLocation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subdirectory: Option<RepositorySubdirectory>,
}

impl RepositoryBinding {
    /// Creates a repository binding inside `account` at the repository root.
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
        Ok(Self {
            hrn,
            canonical_url,
            subdirectory: None,
        })
    }

    /// Returns a copy rooted at `subdirectory` inside the repository.
    ///
    /// The identity and URL are preserved: two monorepo projects use
    /// two bindings (distinct HRNs) over the same repository URL with
    /// different subdirectories. Passing `None` roots the binding at
    /// the repository root.
    #[must_use]
    pub fn with_subdirectory(mut self, subdirectory: Option<RepositorySubdirectory>) -> Self {
        self.subdirectory = subdirectory;
        self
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

    /// Returns the project root within the repository, when it is not
    /// the repository root.
    #[must_use]
    pub fn subdirectory(&self) -> Option<&RepositorySubdirectory> {
        self.subdirectory.as_ref()
    }
}

impl fmt::Debug for RepositoryBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The canonical URL field delegates to CanonicalLocation's
        // manual Debug, so userinfo is redacted exactly as in
        // Serialize/Display.
        f.debug_struct("RepositoryBinding")
            .field("hrn", &self.hrn)
            .field("canonical_url", &self.canonical_url)
            .field("subdirectory", &self.subdirectory)
            .finish()
    }
}

impl<'de> Deserialize<'de> for RepositoryBinding {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RepositoryBindingRecord {
            hrn: Hrn,
            canonical_url: CanonicalLocation,
            #[serde(default)]
            subdirectory: Option<RepositorySubdirectory>,
        }

        let record = RepositoryBindingRecord::deserialize(deserializer)?;
        let hrn = &record.hrn;
        if hrn.service() != HRN_SERVICE || hrn.resource_type() != HRN_REPOSITORY_TYPE {
            return Err(de::Error::custom(
                RegistryError::InvalidIdentifier("repository binding").to_string(),
            ));
        }
        Self::new(
            hrn.partition(),
            hrn.region(),
            hrn.account(),
            hrn.resource_path(),
            record.canonical_url,
        )
        .map(|binding| binding.with_subdirectory(record.subdirectory))
        .map_err(de::Error::custom)
    }
}

/// Local, machine-specific binding of a portable [`RepositoryBinding`]
/// to the checkout root on this machine.
///
/// The checkout root differs between machines (two clones of the same
/// repository at different paths resolve to different local paths from
/// the same portable binding and subdirectory). The local root is not
/// serializable on purpose: portable exports carry
/// [`RepositoryBinding`] only, so a local path from one machine never
/// travels to another.
#[derive(Clone, PartialEq, Eq)]
pub struct CheckoutBinding {
    binding_hrn: Hrn,
    checkout_root: PathBuf,
}

impl fmt::Debug for CheckoutBinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The local checkout root is machine-specific and must never
        // appear in Debug output; only the portable HRN is shown.
        f.debug_struct("CheckoutBinding")
            .field("binding_hrn", &self.binding_hrn)
            .field("checkout_root", &"<local>")
            .finish()
    }
}

impl CheckoutBinding {
    /// Links a portable repository binding to a local checkout root.
    ///
    /// The binding HRN must be a `Repository` HRN of this service. The
    /// checkout root must be absolute, must not contain `..` segments
    /// and must not carry control characters; otherwise the call fails
    /// with [`RegistryError::InvalidPath`]. No filesystem entry is
    /// created, moved or checked here.
    pub fn new(binding_hrn: Hrn, checkout_root: impl Into<PathBuf>) -> Result<Self, RegistryError> {
        if binding_hrn.service() != HRN_SERVICE
            || binding_hrn.resource_type() != HRN_REPOSITORY_TYPE
        {
            return Err(RegistryError::InvalidIdentifier("repository binding"));
        }
        let checkout_root = checkout_root.into();
        let text = checkout_root.to_str().ok_or(RegistryError::InvalidPath)?;
        if text.is_empty()
            || text.len() > 4096
            || text.chars().any(char::is_control)
            || !checkout_root.is_absolute()
            || checkout_root
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(RegistryError::InvalidPath);
        }
        Ok(Self {
            binding_hrn,
            checkout_root,
        })
    }

    /// Returns the portable binding HRN this checkout resolves.
    #[must_use]
    pub fn binding_hrn(&self) -> &Hrn {
        &self.binding_hrn
    }

    /// Returns the local checkout root.
    #[must_use]
    pub fn checkout_root(&self) -> &Path {
        &self.checkout_root
    }

    /// Resolves the repository root or subdirectory beneath this
    /// checkout root.
    ///
    /// Containment here is lexical only: core is pure and performs no
    /// filesystem access, so a symlinked segment inside the checkout
    /// can still point outside the root on disk. The subdirectory
    /// itself is validated relative (see [`RepositorySubdirectory`]),
    /// and a lexical escape is refused with
    /// [`RegistryError::InvalidPath`]. On-disk validation, including
    /// rejecting symlinks that escape the checkout, lives in the
    /// backlog/filesystem layer, which revalidates every root
    /// resolved here before use.
    pub fn resolve_root(
        &self,
        subdirectory: Option<&RepositorySubdirectory>,
    ) -> Result<PathBuf, RegistryError> {
        let mut path = self.checkout_root.clone();
        if let Some(subdirectory) = subdirectory {
            for segment in subdirectory.as_str().split('/') {
                if segment.is_empty() || segment == "." || segment == ".." {
                    return Err(RegistryError::InvalidPath);
                }
                path.push(segment);
            }
        }
        if !path.starts_with(&self.checkout_root)
            || path
                .components()
                .any(|component| matches!(component, Component::ParentDir))
        {
            return Err(RegistryError::InvalidPath);
        }
        Ok(path)
    }

    /// Resolves `binding` beneath this checkout root.
    ///
    /// The binding must belong to the same account and be the exact
    /// portable binding this checkout is bound to; a different
    /// binding is refused instead of silently resolving another
    /// repository.
    pub fn resolve_binding(&self, binding: &RepositoryBinding) -> Result<PathBuf, RegistryError> {
        if binding.account() != self.binding_hrn.account() {
            return Err(RegistryError::AccountMismatch);
        }
        if binding.hrn() != &self.binding_hrn {
            return Err(RegistryError::BindingMismatch);
        }
        self.resolve_root(binding.subdirectory())
    }
}

/// Resolved local root of one repository binding of a project.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedRepositoryRoot {
    binding_hrn: Hrn,
    path: PathBuf,
}

impl fmt::Debug for ResolvedRepositoryRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The resolved path is a local absolute path; Debug shows only
        // the portable binding HRN plus a non-identifying marker.
        f.debug_struct("ResolvedRepositoryRoot")
            .field("binding_hrn", &self.binding_hrn)
            .field("path", &"<local>")
            .finish()
    }
}

impl ResolvedRepositoryRoot {
    /// Returns the portable repository binding HRN.
    #[must_use]
    pub fn binding_hrn(&self) -> &Hrn {
        &self.binding_hrn
    }

    /// Returns the local project root resolved for this binding.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Local resolution of every repository binding of one project on one
/// machine.
///
/// Roots appear in project binding order. Bindings with no local
/// checkout are listed in [`Self::unbound`] instead of being guessed.
/// A project without repository bindings resolves to an empty,
/// complete result: a project needs no code.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProjectCodeResolution {
    roots: Vec<ResolvedRepositoryRoot>,
    unbound: Vec<Hrn>,
}

impl ProjectCodeResolution {
    /// Resolved roots of bound repositories, in project binding order.
    #[must_use]
    pub fn roots(&self) -> &[ResolvedRepositoryRoot] {
        &self.roots
    }

    /// Repository bindings with no local checkout on this machine.
    #[must_use]
    pub fn unbound(&self) -> &[Hrn] {
        &self.unbound
    }

    /// Whether every repository binding of the project resolved locally.
    /// A project without code is complete with no roots.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.unbound.is_empty()
    }
}

/// Resolves the portable repository bindings of `project` against the
/// local `checkouts` of one machine.
///
/// Each project binding with a matching checkout resolves to the
/// checkout root joined with the binding subdirectory; the same
/// portable project and bindings therefore resolve under different
/// local paths on two machines. A binding without a matching checkout
/// is reported as unbound (never guessed from directory names), and a
/// project with no repository bindings resolves complete with no
/// roots.
///
/// Resolution is lexical (pure path joining in core): the filesystem
/// is not inspected, so a symlink segment inside a checkout that
/// points outside it is not detected here. Callers using the resolved
/// paths against a real checkout must revalidate them on disk in the
/// filesystem layer; the backlog adapter does.
pub fn resolve_project_code_roots(
    project: &Project,
    checkouts: &[CheckoutBinding],
) -> Result<ProjectCodeResolution, RegistryError> {
    let mut seen = std::collections::BTreeSet::new();
    for checkout in checkouts {
        if !seen.insert(checkout.binding_hrn().canonical()) {
            return Err(RegistryError::DuplicateCheckoutBinding);
        }
    }
    let mut roots = Vec::new();
    let mut unbound = Vec::new();
    for binding in project.repositories() {
        match checkouts
            .iter()
            .find(|checkout| checkout.binding_hrn() == binding.hrn())
        {
            Some(checkout) => {
                let path = checkout.resolve_binding(binding)?;
                roots.push(ResolvedRepositoryRoot {
                    binding_hrn: binding.hrn().clone(),
                    path,
                });
            }
            None => unbound.push(binding.hrn().clone()),
        }
    }
    Ok(ProjectCodeResolution { roots, unbound })
}

/// Project linking one owning task source and zero or more code repositories.
///
/// A project never requires a repository and never owns a second task source:
/// registering repositories only adds bindings, so files and tasks are not
/// duplicated. Since HDB-381 a project may also belong to one logical
/// [`Workspace`] of the same account; the assignment is optional at
/// registration time, so projects created before workspaces existed read
/// back unchanged with no workspace assigned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Project {
    hrn: Hrn,
    name: String,
    owner_source: SourceId,
    repositories: Vec<RepositoryBinding>,
    workspace_hrn: Option<Hrn>,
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
            workspace_hrn: None,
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

    /// Returns the assigned workspace HRN, when one is assigned.
    ///
    /// Projects registered before workspaces existed have none; the
    /// personal local catalog assigns the implicit personal workspace
    /// (HDB-382) without changing the project identity.
    #[must_use]
    pub fn workspace_hrn(&self) -> Option<&Hrn> {
        self.workspace_hrn.as_ref()
    }

    /// Returns a copy assigned to `workspace`.
    ///
    /// The workspace must belong to the project account; a workspace
    /// from another account is an account mismatch and the copy is
    /// never produced.
    ///
    /// Reassigning replaces the previous assignment: calling this
    /// twice with different workspaces of the same account keeps
    /// the last one, silently. Downstream, a store's
    /// `insert_project` detects the reassignment as a conflict by
    /// value equality with the stored record, while
    /// `replace_project` accepts it as a plain replacement.
    pub fn with_workspace(&self, workspace: &Workspace) -> Result<Project, RegistryError> {
        if workspace.account() != self.account()
            || workspace.hrn().service() != HRN_SERVICE
            || workspace.hrn().resource_type() != HRN_WORKSPACE_TYPE
        {
            return Err(RegistryError::AccountMismatch);
        }
        Ok(Self {
            hrn: self.hrn.clone(),
            name: self.name.clone(),
            owner_source: self.owner_source.clone(),
            repositories: self.repositories.clone(),
            workspace_hrn: Some(workspace.hrn().clone()),
        })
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
                workspace_hrn: self.workspace_hrn.clone(),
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
            workspace_hrn: self.workspace_hrn.clone(),
        })
    }
}

impl<'de> Deserialize<'de> for Project {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        // `workspace_hrn` is additive with a default, so a record
        // written before workspaces existed (HDB-381) still reads
        // back with the same identity and no workspace assigned.
        #[derive(Deserialize)]
        struct ProjectRecord {
            hrn: Hrn,
            name: String,
            owner_source: SourceId,
            repositories: Vec<RepositoryBinding>,
            #[serde(default)]
            workspace_hrn: Option<Hrn>,
        }

        let record = ProjectRecord::deserialize(deserializer)?;
        let hrn = &record.hrn;
        if hrn.service() != HRN_SERVICE || hrn.resource_type() != HRN_PROJECT_TYPE {
            return Err(de::Error::custom(
                RegistryError::InvalidIdentifier("project").to_string(),
            ));
        }
        let mut project = Project::new(
            hrn.partition(),
            hrn.region(),
            hrn.account(),
            hrn.resource_path(),
            record.name,
            record.owner_source,
            record.repositories,
        )
        .map_err(de::Error::custom)?;
        if let Some(workspace_hrn) = record.workspace_hrn {
            if workspace_hrn.account() != project.account() {
                return Err(de::Error::custom(
                    RegistryError::AccountMismatch.to_string(),
                ));
            }
            if workspace_hrn.service() != HRN_SERVICE
                || workspace_hrn.resource_type() != HRN_WORKSPACE_TYPE
            {
                return Err(de::Error::custom(
                    RegistryError::InvalidIdentifier("project workspace").to_string(),
                ));
            }
            project.workspace_hrn = Some(workspace_hrn);
        }
        Ok(project)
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

/// Logical collaboration space inside one account (HDB-381).
///
/// A workspace coordinates the projects of its account; it is not a
/// repository, an organization or a local manifest. The local
/// workspace file and its directories keep their own identity: this
/// type carries no path and no filesystem state, and reopening a
/// replica of the same workspace yields the same HRN.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Workspace {
    hrn: Hrn,
    name: String,
}

impl Workspace {
    /// Creates a workspace inside `account`.
    pub fn new(
        partition: &str,
        region: &str,
        account: &str,
        workspace_path: &str,
        name: impl Into<String>,
    ) -> Result<Self, RegistryError> {
        let name = name.into();
        if name.trim().is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
            return Err(RegistryError::InvalidIdentifier("workspace name"));
        }
        let hrn = Hrn::new(
            partition,
            HRN_SERVICE,
            region,
            account,
            HRN_WORKSPACE_TYPE,
            workspace_path,
        )
        .map_err(|_| RegistryError::InvalidHrn)?;
        Ok(Self { hrn, name })
    }

    /// Returns the canonical workspace HRN.
    #[must_use]
    pub fn hrn(&self) -> &Hrn {
        &self.hrn
    }

    /// Returns the verified account owning the workspace.
    #[must_use]
    pub fn account(&self) -> &str {
        self.hrn.account()
    }

    /// Returns the display name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl<'de> Deserialize<'de> for Workspace {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct WorkspaceRecord {
            hrn: Hrn,
            name: String,
        }

        let record = WorkspaceRecord::deserialize(deserializer)?;
        let hrn = &record.hrn;
        if hrn.service() != HRN_SERVICE || hrn.resource_type() != HRN_WORKSPACE_TYPE {
            return Err(de::Error::custom(
                RegistryError::InvalidIdentifier("workspace").to_string(),
            ));
        }
        Self::new(
            hrn.partition(),
            hrn.region(),
            hrn.account(),
            hrn.resource_path(),
            record.name,
        )
        .map_err(de::Error::custom)
    }
}

/// Optional, overlapping grouping of projects of one workspace (HDB-381).
///
/// A group only relates projects: it owns no tasks, grants no
/// permission and creates no write authority. Membership is many to
/// many, so one project may appear in several groups while remaining
/// a single project. Groups never nest in this cut: members are
/// project HRNs only. Removing a group removes only its membership
/// links; the projects, their sources and everything recorded
/// against them are untouched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProjectGroup {
    hrn: Hrn,
    name: String,
    workspace_hrn: Hrn,
    members: Vec<Hrn>,
}

impl ProjectGroup {
    /// Creates a group inside `account` and `workspace_hrn`.
    ///
    /// The workspace and every member must belong to `account`;
    /// members must be project HRNs of this service and appear once.
    ///
    /// The members arrive as bare HRNs, so this constructor cannot
    /// verify that a member project actually belongs to
    /// `workspace_hrn`: it only checks the account, the project
    /// type and that members appear once, and a member of another
    /// workspace of the same account is admitted. The "only
    /// projects of the workspace" invariant is enforced by
    /// [`Self::with_project`] over loaded projects, whose assigned
    /// workspace is known. Callers building a group from catalogs
    /// (HDB-382) must therefore validate membership themselves —
    /// resolve each HRN to its `Project` and check its assigned
    /// workspace before grouping — or construct the group empty
    /// and attach each project with `with_project`.
    pub fn new(
        partition: &str,
        region: &str,
        account: &str,
        group_path: &str,
        name: impl Into<String>,
        workspace_hrn: Hrn,
        members: Vec<Hrn>,
    ) -> Result<Self, RegistryError> {
        let name = name.into();
        if name.trim().is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
            return Err(RegistryError::InvalidIdentifier("group name"));
        }
        if workspace_hrn.account() != account
            || workspace_hrn.service() != HRN_SERVICE
            || workspace_hrn.resource_type() != HRN_WORKSPACE_TYPE
        {
            return Err(RegistryError::AccountMismatch);
        }
        let mut seen = std::collections::BTreeSet::new();
        for member in &members {
            if member.account() != account {
                return Err(RegistryError::AccountMismatch);
            }
            if member.service() != HRN_SERVICE || member.resource_type() != HRN_PROJECT_TYPE {
                return Err(RegistryError::InvalidIdentifier("group member"));
            }
            if !seen.insert(member.canonical()) {
                return Err(RegistryError::DuplicateGroupMember);
            }
        }
        let hrn = Hrn::new(
            partition,
            HRN_SERVICE,
            region,
            account,
            HRN_PROJECT_GROUP_TYPE,
            group_path,
        )
        .map_err(|_| RegistryError::InvalidHrn)?;
        Ok(Self {
            hrn,
            name,
            workspace_hrn,
            members,
        })
    }

    /// Returns the canonical group HRN.
    #[must_use]
    pub fn hrn(&self) -> &Hrn {
        &self.hrn
    }

    /// Returns the verified account owning the group.
    #[must_use]
    pub fn account(&self) -> &str {
        self.hrn.account()
    }

    /// Returns the display name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the workspace whose projects this group relates.
    #[must_use]
    pub fn workspace_hrn(&self) -> &Hrn {
        &self.workspace_hrn
    }

    /// Returns the member project HRNs, each once, in attach order.
    #[must_use]
    pub fn members(&self) -> &[Hrn] {
        &self.members
    }

    /// Whether `project_hrn` is a member of this group.
    #[must_use]
    pub fn contains_project(&self, project_hrn: &Hrn) -> bool {
        self.members.iter().any(|member| member == project_hrn)
    }

    /// Returns a copy with `project` as a member, or the copy
    /// unchanged when the project is already a member.
    ///
    /// Attaching is idempotent and never duplicates the project.
    /// The project must belong to the group account and to the
    /// group workspace; a project of another workspace, assigned
    /// or not, is refused instead of silently grouped.
    pub fn with_project(
        &self,
        project: &Project,
    ) -> Result<(ProjectGroup, AttachOutcome), RegistryError> {
        if project.account() != self.account() {
            return Err(RegistryError::AccountMismatch);
        }
        if project.workspace_hrn() != Some(&self.workspace_hrn) {
            return Err(RegistryError::WorkspaceMismatch);
        }
        if self.contains_project(project.hrn()) {
            return Ok((self.clone(), AttachOutcome::AlreadyAttached));
        }
        let mut members = self.members.clone();
        members.push(project.hrn().clone());
        Ok((
            Self {
                hrn: self.hrn.clone(),
                name: self.name.clone(),
                workspace_hrn: self.workspace_hrn.clone(),
                members,
            },
            AttachOutcome::Attached,
        ))
    }

    /// Returns a copy without the membership of `project_hrn`.
    ///
    /// Removing a membership never touches the project, its owning
    /// source or anything recorded against them. A project from
    /// another account is an account mismatch; an absent membership
    /// is not found.
    pub fn without_project(&self, project_hrn: &Hrn) -> Result<ProjectGroup, RegistryError> {
        if project_hrn.account() != self.account() {
            return Err(RegistryError::AccountMismatch);
        }
        let position = self
            .members
            .iter()
            .position(|member| member == project_hrn)
            .ok_or(RegistryError::GroupMemberNotFound)?;
        let mut members = self.members.clone();
        members.remove(position);
        Ok(Self {
            hrn: self.hrn.clone(),
            name: self.name.clone(),
            workspace_hrn: self.workspace_hrn.clone(),
            members,
        })
    }
}

impl<'de> Deserialize<'de> for ProjectGroup {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct ProjectGroupRecord {
            hrn: Hrn,
            name: String,
            workspace_hrn: Hrn,
            members: Vec<Hrn>,
        }

        let record = ProjectGroupRecord::deserialize(deserializer)?;
        let hrn = &record.hrn;
        if hrn.service() != HRN_SERVICE || hrn.resource_type() != HRN_PROJECT_GROUP_TYPE {
            return Err(de::Error::custom(
                RegistryError::InvalidIdentifier("project group").to_string(),
            ));
        }
        Self::new(
            hrn.partition(),
            hrn.region(),
            hrn.account(),
            hrn.resource_path(),
            record.name,
            record.workspace_hrn,
            record.members,
        )
        .map_err(de::Error::custom)
    }
}

/// Project HRNs across `groups`, each listed once, in
/// first-appearance order.
///
/// A project belonging to several groups appears a single time, so
/// querying overlapping groups never duplicates it. Every group
/// must belong to the same account; a mix of accounts is an account
/// mismatch instead of a silent cross-account union.
pub fn projects_in_groups(groups: &[ProjectGroup]) -> Result<Vec<Hrn>, RegistryError> {
    let mut seen = std::collections::BTreeSet::new();
    let mut projects = Vec::new();
    let mut account: Option<&str> = None;
    for group in groups {
        match account {
            None => account = Some(group.account()),
            Some(expected) if expected != group.account() => {
                return Err(RegistryError::AccountMismatch);
            }
            Some(_) => {}
        }
        for member in group.members() {
            if seen.insert(member.canonical()) {
                projects.push(member.clone());
            }
        }
    }
    Ok(projects)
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
