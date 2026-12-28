//! Federation identity (HDB-158): revision values, global
//! work-item identities, navigation targets and external
//! references; no freshness or coverage rule lives here.

use std::collections::BTreeSet;
use std::fmt;

use hodei_hrn::Hrn;

use super::FederationModelError;
use crate::registry::{
    AuthorityMode, BacklogSource, BoardView, CanonicalLocation, Project, SourceId,
    HRN_BACKLOG_SOURCE_TYPE,
};
use crate::work_item::HRN_SERVICE;

/// Revision kind tag for a Git commit SHA.
pub const REVISION_KIND_GIT_SHA: &str = "git-sha";
/// Revision kind tag for an external provider generation.
pub const REVISION_KIND_PROVIDER_GENERATION: &str = "provider-generation";
/// Maximum bytes accepted for a revision value.
pub const MAX_REVISION_LEN: usize = 256;

/// Whether a revision identifies a Git commit or a provider generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RevisionKind {
    /// Git commit SHA of the owning repository.
    GitSha,
    /// Opaque generation issued by an external provider.
    ProviderGeneration,
}

impl RevisionKind {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GitSha => REVISION_KIND_GIT_SHA,
            Self::ProviderGeneration => REVISION_KIND_PROVIDER_GENERATION,
        }
    }

    /// Parses the stable wire label.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            REVISION_KIND_GIT_SHA => Some(Self::GitSha),
            REVISION_KIND_PROVIDER_GENERATION => Some(Self::ProviderGeneration),
            _ => None,
        }
    }
}

impl fmt::Display for RevisionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Revision or generation observed for one source.
///
/// Git SHAs and provider generations are not interchangeable: the kind is part
/// of the value and equality, so a composed response can never present a
/// provider generation as a Git revision or vice versa.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SourceRevision {
    kind: RevisionKind,
    value: String,
    provider: Option<String>,
    git_ref: Option<String>,
}

pub(super) fn is_token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.is_ascii()
        && value
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':' | '/' | '@'))
}

impl SourceRevision {
    /// Builds a Git SHA revision for a git ref (for example HEAD).
    pub fn git_sha(
        value: impl Into<String>,
        git_ref: impl Into<String>,
    ) -> Result<Self, FederationModelError> {
        let value = value.into();
        let valid_sha =
            (7..=64).contains(&value.len()) && value.chars().all(|c| c.is_ascii_hexdigit());
        if !valid_sha {
            return Err(FederationModelError::InvalidRevision("gitSha"));
        }
        let git_ref = git_ref.into();
        if !is_token(&git_ref, MAX_REVISION_LEN)
            || git_ref.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(FederationModelError::InvalidRevision("gitRef"));
        }
        Ok(Self {
            kind: RevisionKind::GitSha,
            value: value.to_ascii_lowercase(),
            provider: None,
            git_ref: Some(git_ref),
        })
    }

    /// Builds an opaque external provider generation revision.
    pub fn provider_generation(
        provider: impl Into<String>,
        generation: impl Into<String>,
    ) -> Result<Self, FederationModelError> {
        let provider = provider.into();
        if !is_token(&provider, 128)
            || provider
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(FederationModelError::InvalidRevision("provider"));
        }
        let generation = generation.into();
        if generation.is_empty()
            || generation.len() > MAX_REVISION_LEN
            || generation
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(FederationModelError::InvalidRevision("generation"));
        }
        Ok(Self {
            kind: RevisionKind::ProviderGeneration,
            value: generation,
            provider: Some(provider),
            git_ref: None,
        })
    }

    /// Parses a wire object with kind, value, provider and gitRef parts.
    pub fn from_parts(
        kind: RevisionKind,
        value: &str,
        provider: Option<&str>,
        git_ref: Option<&str>,
    ) -> Result<Self, FederationModelError> {
        match kind {
            RevisionKind::GitSha => {
                if provider.is_some() {
                    return Err(FederationModelError::InvalidRevision("provider"));
                }
                Self::git_sha(value, git_ref.unwrap_or("HEAD"))
            }
            RevisionKind::ProviderGeneration => {
                let provider = provider.ok_or(FederationModelError::InvalidRevision("provider"))?;
                if git_ref.is_some() {
                    return Err(FederationModelError::InvalidRevision("gitRef"));
                }
                Self::provider_generation(provider, value)
            }
        }
    }

    /// Revision kind.
    #[must_use]
    pub fn kind(&self) -> RevisionKind {
        self.kind
    }

    /// Revision value (Git SHA or provider generation).
    #[must_use]
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Provider that issued the generation, when applicable.
    #[must_use]
    pub fn provider(&self) -> Option<&str> {
        self.provider.as_deref()
    }

    /// Git ref the SHA was resolved from, when applicable.
    #[must_use]
    pub fn git_ref(&self) -> Option<&str> {
        self.git_ref.as_deref()
    }

    /// Whether this is a Git SHA revision.
    #[must_use]
    pub const fn is_git_sha(&self) -> bool {
        matches!(self.kind, RevisionKind::GitSha)
    }

    /// Whether this is an external provider generation.
    #[must_use]
    pub const fn is_provider_generation(&self) -> bool {
        matches!(self.kind, RevisionKind::ProviderGeneration)
    }
}

impl fmt::Display for SourceRevision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.kind {
            RevisionKind::GitSha => write!(
                f,
                "{}@{}",
                self.value,
                self.git_ref.as_deref().unwrap_or("HEAD")
            ),
            RevisionKind::ProviderGeneration => write!(
                f,
                "{}#{}",
                self.provider.as_deref().unwrap_or("provider"),
                self.value
            ),
        }
    }
}

/// Global identity of one work item: its owning source HRN plus its visible ID.
///
/// Two sources may expose the same visible ID; the owning source HRN qualifies
/// the identity so both appear as distinct records and mutations address only
/// one owner.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GlobalWorkItemId {
    source_hrn: Hrn,
    visible_id: String,
}

impl GlobalWorkItemId {
    /// Builds the global identity for a visible id owned by a source HRN.
    pub fn new(
        source_hrn: Hrn,
        visible_id: impl Into<String>,
    ) -> Result<Self, FederationModelError> {
        if source_hrn.service() != HRN_SERVICE
            || source_hrn.resource_type() != HRN_BACKLOG_SOURCE_TYPE
        {
            return Err(FederationModelError::InvalidSourceHrn);
        }
        let visible_id = visible_id.into();
        if visible_id.is_empty()
            || visible_id.len() > 128
            || visible_id
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
            || visible_id.contains("::")
        {
            return Err(FederationModelError::InvalidGlobalId);
        }
        Ok(Self {
            source_hrn,
            visible_id,
        })
    }

    /// Parses the canonical form source-hrn::visible-id.
    pub fn parse(value: &str) -> Result<Self, FederationModelError> {
        let (source, visible) = value
            .rsplit_once("::")
            .ok_or(FederationModelError::InvalidGlobalId)?;
        let source_hrn: Hrn = source
            .parse()
            .map_err(|_| FederationModelError::InvalidSourceHrn)?;
        Self::new(source_hrn, visible)
    }

    /// Owning source HRN.
    #[must_use]
    pub fn source_hrn(&self) -> &Hrn {
        &self.source_hrn
    }

    /// Visible task identifier inside the owning source.
    #[must_use]
    pub fn visible_id(&self) -> &str {
        &self.visible_id
    }

    /// Canonical wire form source-hrn::visible-id.
    #[must_use]
    pub fn canonical(&self) -> String {
        format!("{}::{}", self.source_hrn.canonical(), self.visible_id)
    }
}

impl fmt::Display for GlobalWorkItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical())
    }
}

/// Kind of navigation target exposed by a project selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavigationKind {
    /// The project's planning repository (its single owning task source).
    PlanningRepository,
    /// A code repository binding (never owns tasks).
    CodeRepository,
    /// A read-only board view definition.
    BoardView,
}

impl NavigationKind {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PlanningRepository => "planning-repository",
            Self::CodeRepository => "code-repository",
            Self::BoardView => "board-view",
        }
    }
}

impl fmt::Display for NavigationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One navigation entry of a project selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavigationEntry {
    kind: NavigationKind,
    hrn: Hrn,
    name: String,
    location: Option<CanonicalLocation>,
    source_id: Option<SourceId>,
    editable: bool,
}

impl NavigationEntry {
    /// Navigation kind.
    #[must_use]
    pub fn kind(&self) -> NavigationKind {
        self.kind
    }

    /// Canonical HRN of the navigation target.
    #[must_use]
    pub fn hrn(&self) -> &Hrn {
        &self.hrn
    }

    /// Display name of the target.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Canonical location when the target has one (planning/code repositories).
    #[must_use]
    pub fn location(&self) -> Option<&CanonicalLocation> {
        self.location.as_ref()
    }

    /// Owning task source, when the target reads one.
    #[must_use]
    pub fn source_id(&self) -> Option<&SourceId> {
        self.source_id.as_ref()
    }

    /// Whether edits through Boards are allowed on this target.
    ///
    /// Only a planning repository whose source is owner-mode and read-write is
    /// editable; code repositories and board views are never editable.
    #[must_use]
    pub const fn editable(&self) -> bool {
        self.editable
    }
}

/// Builds the navigation of a project selection without creating a second
/// task authority.
///
/// The project's owning source is the single planning repository; code
/// repository bindings and board views are navigation-only targets. The
/// function fails if a code binding or view claims to be an editable task
/// authority.
pub fn project_navigation(
    project: &Project,
    source: &BacklogSource,
    views: &[BoardView],
) -> Result<Vec<NavigationEntry>, FederationModelError> {
    if source.source_id() != project.owner_source() {
        return Err(FederationModelError::InvalidNavigation(
            "planning repository must be the owning source",
        ));
    }
    let mut entries = Vec::with_capacity(1 + project.repositories().len() + views.len());
    let editable = source.is_editable() && source.authority_mode() == AuthorityMode::Owner;
    entries.push(NavigationEntry {
        kind: NavigationKind::PlanningRepository,
        hrn: source.hrn().clone(),
        name: source.source_id().to_string(),
        location: Some(source.canonical_location().clone()),
        source_id: Some(source.source_id().clone()),
        editable,
    });
    for repository in project.repositories() {
        entries.push(NavigationEntry {
            kind: NavigationKind::CodeRepository,
            hrn: repository.hrn().clone(),
            name: repository.hrn().resource_path().to_string(),
            location: Some(repository.canonical_url().clone()),
            source_id: None,
            editable: false,
        });
    }
    let mut seen_views = BTreeSet::new();
    for view in views {
        if view.project_hrn() != project.hrn() || view.account() != project.account() {
            return Err(FederationModelError::InvalidNavigation(
                "view must belong to the selected project",
            ));
        }
        if !seen_views.insert(view.hrn().canonical()) {
            return Err(FederationModelError::InvalidNavigation("duplicate view"));
        }
        entries.push(NavigationEntry {
            kind: NavigationKind::BoardView,
            hrn: view.hrn().clone(),
            name: view.name().to_string(),
            location: None,
            source_id: Some(view.source_id().clone()),
            editable: false,
        });
    }
    Ok(entries)
}

/// Opaque reference to work owned by another product.
///
/// Boards carries external references through the owning product's declared
/// contract. It never dereferences a graph service directly or copies the
/// referenced catalog/work as a second authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalReference {
    owner_product: String,
    contract: String,
    reference: String,
}

impl ExternalReference {
    /// Builds an external reference owned by a product under a contract.
    pub fn new(
        owner_product: impl Into<String>,
        contract: impl Into<String>,
        reference: impl Into<String>,
    ) -> Result<Self, FederationModelError> {
        let owner_product = owner_product.into();
        if !is_token(&owner_product, 128) {
            return Err(FederationModelError::InvalidExternalReference(
                "ownerProduct",
            ));
        }
        let contract = contract.into();
        if !is_token(&contract, 128) {
            return Err(FederationModelError::InvalidExternalReference("contract"));
        }
        let reference = reference.into();
        if reference.is_empty()
            || reference.len() > 1024
            || reference
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(FederationModelError::InvalidExternalReference("reference"));
        }
        Ok(Self {
            owner_product,
            contract,
            reference,
        })
    }

    /// Product that owns the referenced work.
    #[must_use]
    pub fn owner_product(&self) -> &str {
        &self.owner_product
    }

    /// Contract used to resolve the reference through its owner.
    #[must_use]
    pub fn contract(&self) -> &str {
        &self.contract
    }

    /// Opaque owner-owned reference value.
    #[must_use]
    pub fn reference(&self) -> &str {
        &self.reference
    }
}
