//! Registry and scope-selection use cases over verified principals.
//!
//! Every operation receives a [`VerifiedContext`] produced by
//! `hodei_authz::verify_principal` through a `PrincipalAuthenticator`. The
//! tenant of any registration is derived from that context; resource lookups
//! explicitly compare the account of the resource HRN with the verified
//! account and deny mismatches with the same `NotFound` error used for absent
//! resources, so cross-account probes cannot reveal existence.

use std::fmt;
use std::sync::Arc;

use hodei_authz::VerifiedContext;
use hodei_boards_core::{
    preview_discoveries as core_preview_discoveries, AttachOutcome, AuthorityMode, BacklogSource,
    BoardView, CanonicalLocation, DiscoveryPreview, ObservedCheckout, Project, RegistryError,
    RepositoryBinding, SourceCapabilities, SourceId, WorkItemRef, HRN_BACKLOG_SOURCE_TYPE,
    HRN_PROJECT_TYPE, HRN_SERVICE,
};
use hodei_boards_store::registry::{RegistryStore, StoreError};
use hodei_hrn::Hrn;

use crate::audit::{AuditRecord, AuditSink};
use crate::authz::{DEFAULT_PARTITION, DEFAULT_REGION};

/// Failure of a registry or scope-selection use case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeError {
    /// The resource is absent from the verified account or belongs to another
    /// account. Both cases deliberately share one error so existence is not
    /// revealed.
    NotFound,
    /// The request is invalid for an already-authenticated principal.
    InvalidInput(String),
    /// The identity is already registered with different content.
    Conflict(String),
    /// The source does not accept edits through Boards.
    NotEditable(String),
    /// The backing store is unavailable or inconsistent.
    Storage(String),
}

impl fmt::Display for ScopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str("resource not found"),
            Self::InvalidInput(reason) => write!(f, "invalid request: {reason}"),
            Self::Conflict(identity) => write!(f, "conflicting registration for {identity}"),
            Self::NotEditable(identity) => write!(f, "source is not editable: {identity}"),
            Self::Storage(reason) => write!(f, "registry storage unavailable: {reason}"),
        }
    }
}

impl std::error::Error for ScopeError {}

impl From<RegistryError> for ScopeError {
    fn from(error: RegistryError) -> Self {
        Self::InvalidInput(error.to_string())
    }
}

impl From<StoreError> for ScopeError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Conflict(identity) => Self::Conflict(identity),
            StoreError::Poisoned => Self::Storage("lock poisoned".to_string()),
        }
    }
}

/// Input for registering a task source. The account comes from the verified
/// context, never from this request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterSource {
    /// Stable source identifier.
    pub source_id: SourceId,
    /// Canonical location of the source.
    pub canonical_location: CanonicalLocation,
    /// Authority mode of the source.
    pub authority_mode: AuthorityMode,
    /// Available capabilities.
    pub capabilities: SourceCapabilities,
}

/// Input for linking a code repository to a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryInput {
    /// Repository path segment inside the Boards HRN.
    pub repository_path: String,
    /// Canonical repository URL.
    pub canonical_url: CanonicalLocation,
}

/// Input for registering a project. The account comes from the verified
/// context, never from this request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterProject {
    /// Project path segment inside the Boards HRN.
    pub project_path: String,
    /// Project display name.
    pub name: String,
    /// Stable identifier of the owning task source.
    pub owner_source: SourceId,
    /// Code-repository bindings (zero or more).
    pub repositories: Vec<RepositoryInput>,
}

/// Input for registering a board view. The account comes from the verified
/// context, never from this request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterView {
    /// View path segment inside the Boards HRN.
    pub view_path: String,
    /// View display name.
    pub name: String,
    /// Path segment of the project the view belongs to.
    pub project_path: String,
    /// Task source the view reads.
    pub source_id: SourceId,
}

/// Selected project scope: one owning task source, its repositories and the
/// project's views. Repositories never carry copies of tasks or source files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeSelection {
    project: Project,
    source: BacklogSource,
    views: Vec<BoardView>,
}

impl ScopeSelection {
    /// Returns the selected project.
    #[must_use]
    pub fn project(&self) -> &Project {
        &self.project
    }

    /// Returns the single owning task source of the project.
    #[must_use]
    pub fn source(&self) -> &BacklogSource {
        &self.source
    }

    /// Returns the code-repository bindings of the project.
    #[must_use]
    pub fn repositories(&self) -> &[RepositoryBinding] {
        self.project.repositories()
    }

    /// Returns the views attached to the project.
    #[must_use]
    pub fn views(&self) -> &[BoardView] {
        &self.views
    }

    /// Returns the verified account of the selection.
    #[must_use]
    pub fn account(&self) -> &str {
        self.project.account()
    }
}

/// Registry and scope-selection use cases.
pub struct RegistryService {
    store: Arc<dyn RegistryStore>,
    audit: Arc<dyn AuditSink>,
}

impl RegistryService {
    /// Builds the service over a registry store and an audit sink.
    pub fn new(store: Arc<dyn RegistryStore>, audit: Arc<dyn AuditSink>) -> Self {
        Self { store, audit }
    }

    fn record(
        &self,
        action: &'static str,
        context: &VerifiedContext,
        source: Option<SourceId>,
        outcome: &'static str,
    ) {
        self.audit
            .record(AuditRecord::new(action, context, source, outcome));
    }

    /// Registers a task source in the verified account.
    pub fn register_source(
        &self,
        context: &VerifiedContext,
        input: RegisterSource,
    ) -> Result<BacklogSource, ScopeError> {
        let account = context.account().as_str();
        let source = match BacklogSource::new(
            DEFAULT_PARTITION,
            DEFAULT_REGION,
            account,
            input.source_id.clone(),
            input.canonical_location,
            input.authority_mode,
            input.capabilities,
        ) {
            Ok(source) => source,
            Err(error) => {
                self.record("register_source", context, Some(input.source_id), "error");
                return Err(error.into());
            }
        };
        match self.store.insert_source(source.clone()) {
            Ok(()) => {
                self.record(
                    "register_source",
                    context,
                    Some(source.source_id().clone()),
                    "allowed",
                );
                Ok(source)
            }
            Err(error) => {
                let outcome = match &error {
                    StoreError::Conflict(_) => "conflict",
                    StoreError::Poisoned => "error",
                };
                self.record(
                    "register_source",
                    context,
                    Some(source.source_id().clone()),
                    outcome,
                );
                Err(error.into())
            }
        }
    }

    /// Registers a project in the verified account, linking its owning source
    /// and zero or more code repositories.
    pub fn register_project(
        &self,
        context: &VerifiedContext,
        input: RegisterProject,
    ) -> Result<Project, ScopeError> {
        let account = context.account().as_str();
        let owner_source = match self.store.source(account, &input.owner_source)? {
            Some(source) => source,
            None => {
                self.record(
                    "register_project",
                    context,
                    Some(input.owner_source.clone()),
                    "not_found",
                );
                return Err(ScopeError::NotFound);
            }
        };
        if owner_source.account() != account {
            self.record(
                "register_project",
                context,
                Some(input.owner_source.clone()),
                "not_found",
            );
            return Err(ScopeError::NotFound);
        }

        let mut repositories = Vec::with_capacity(input.repositories.len());
        for repository in &input.repositories {
            repositories.push(RepositoryBinding::new(
                DEFAULT_PARTITION,
                DEFAULT_REGION,
                account,
                &repository.repository_path,
                repository.canonical_url.clone(),
            )?);
        }
        let project = Project::new(
            DEFAULT_PARTITION,
            DEFAULT_REGION,
            account,
            &input.project_path,
            input.name,
            input.owner_source.clone(),
            repositories,
        )?;
        self.store
            .insert_project(project.clone())
            .map_err(|error| {
                let outcome = match &error {
                    StoreError::Conflict(_) => "conflict",
                    StoreError::Poisoned => "error",
                };
                self.record(
                    "register_project",
                    context,
                    Some(input.owner_source.clone()),
                    outcome,
                );
                ScopeError::from(error)
            })?;
        self.record(
            "register_project",
            context,
            Some(project.owner_source().clone()),
            "allowed",
        );
        Ok(project)
    }

    fn load_project_for_attach(
        &self,
        context: &VerifiedContext,
        project_hrn: &Hrn,
        action: &'static str,
    ) -> Result<Project, ScopeError> {
        let account = context.account().as_str();
        if project_hrn.account() != account {
            self.record(action, context, None, "not_found");
            return Err(ScopeError::NotFound);
        }
        if project_hrn.service() != HRN_SERVICE || project_hrn.resource_type() != HRN_PROJECT_TYPE {
            self.record(action, context, None, "error");
            return Err(ScopeError::InvalidInput(
                "not a Boards project HRN".to_string(),
            ));
        }
        let project = match self.store.project(account, project_hrn)? {
            Some(project) if project.account() == account => project,
            _ => {
                self.record(action, context, None, "not_found");
                return Err(ScopeError::NotFound);
            }
        };
        Ok(project)
    }

    /// Attaches one repository binding to a registered project.
    ///
    /// Repeating the attach with the same identity and repository URL
    /// is idempotent ([`AttachOutcome::AlreadyAttached`]) and never
    /// duplicates the binding. The project keeps its single owning
    /// task source: repositories are links, never second sources.
    pub fn attach_repository(
        &self,
        context: &VerifiedContext,
        project_hrn: &Hrn,
        binding: RepositoryBinding,
    ) -> Result<(Project, AttachOutcome), ScopeError> {
        let project = self.load_project_for_attach(context, project_hrn, "attach_repository")?;
        let (next, outcome) = match project.with_repository(binding.clone()) {
            Ok(pair) => pair,
            Err(RegistryError::RepositoryConflict | RegistryError::RepositoryUrlConflict) => {
                self.record(
                    "attach_repository",
                    context,
                    Some(project.owner_source().clone()),
                    "conflict",
                );
                return Err(ScopeError::Conflict(binding.hrn().canonical()));
            }
            Err(RegistryError::AccountMismatch) => {
                self.record(
                    "attach_repository",
                    context,
                    Some(project.owner_source().clone()),
                    "not_found",
                );
                return Err(ScopeError::NotFound);
            }
            Err(error) => return Err(error.into()),
        };
        self.store.replace_project(next.clone()).map_err(|error| {
            let outcome = match &error {
                StoreError::Conflict(_) => "conflict",
                StoreError::Poisoned => "error",
            };
            self.record(
                "attach_repository",
                context,
                Some(next.owner_source().clone()),
                outcome,
            );
            ScopeError::from(error)
        })?;
        self.record(
            "attach_repository",
            context,
            Some(next.owner_source().clone()),
            "allowed",
        );
        Ok((next, outcome))
    }

    /// Detaches one repository binding from a registered project.
    ///
    /// This is a registry-only transition: no checkout, file, or Git
    /// data is deleted or modified by detaching.
    pub fn detach_repository(
        &self,
        context: &VerifiedContext,
        project_hrn: &Hrn,
        binding_hrn: &Hrn,
    ) -> Result<Project, ScopeError> {
        let project = self.load_project_for_attach(context, project_hrn, "detach_repository")?;
        let next = match project.without_repository(binding_hrn) {
            Ok(project) => project,
            Err(RegistryError::AccountMismatch | RegistryError::RepositoryNotFound) => {
                self.record(
                    "detach_repository",
                    context,
                    Some(project.owner_source().clone()),
                    "not_found",
                );
                return Err(ScopeError::NotFound);
            }
            Err(error) => return Err(error.into()),
        };
        self.store.replace_project(next.clone()).map_err(|error| {
            let outcome = match &error {
                StoreError::Conflict(_) => "conflict",
                StoreError::Poisoned => "error",
            };
            self.record(
                "detach_repository",
                context,
                Some(next.owner_source().clone()),
                outcome,
            );
            ScopeError::from(error)
        })?;
        self.record(
            "detach_repository",
            context,
            Some(next.owner_source().clone()),
            "allowed",
        );
        Ok(next)
    }

    /// Previews observed checkouts against the bindings registered
    /// for a project, without attaching anything.
    ///
    /// Identification is by stable canonical repository identity;
    /// ambiguous matches are reported with both sides named instead
    /// of being guessed.
    pub fn preview_discoveries(
        &self,
        context: &VerifiedContext,
        project_hrn: &Hrn,
        observed: &[ObservedCheckout],
    ) -> Result<DiscoveryPreview, ScopeError> {
        let project = self.load_project_for_attach(context, project_hrn, "preview_discoveries")?;
        let preview = core_preview_discoveries(project.repositories(), observed);
        self.record(
            "preview_discoveries",
            context,
            Some(project.owner_source().clone()),
            "allowed",
        );
        Ok(preview)
    }

    /// Registers a read-only board view over an existing project and source.
    pub fn register_view(
        &self,
        context: &VerifiedContext,
        input: RegisterView,
    ) -> Result<BoardView, ScopeError> {
        let account = context.account().as_str();
        let project_hrn = Hrn::new(
            DEFAULT_PARTITION,
            HRN_SERVICE,
            DEFAULT_REGION,
            account,
            HRN_PROJECT_TYPE,
            &input.project_path,
        )
        .map_err(|_| ScopeError::InvalidInput("project path".to_string()))?;
        let project = match self.store.project(account, &project_hrn)? {
            Some(project) => project,
            None => {
                self.record(
                    "register_view",
                    context,
                    Some(input.source_id.clone()),
                    "not_found",
                );
                return Err(ScopeError::NotFound);
            }
        };
        if project.account() != account {
            self.record(
                "register_view",
                context,
                Some(input.source_id.clone()),
                "not_found",
            );
            return Err(ScopeError::NotFound);
        }
        let source = match self.store.source(account, &input.source_id)? {
            Some(source) if source.account() == account => source,
            _ => {
                self.record(
                    "register_view",
                    context,
                    Some(input.source_id.clone()),
                    "not_found",
                );
                return Err(ScopeError::NotFound);
            }
        };
        if source.source_id() != project.owner_source() {
            self.record(
                "register_view",
                context,
                Some(input.source_id.clone()),
                "error",
            );
            return Err(ScopeError::InvalidInput(
                "view source must be the project's owning source".to_string(),
            ));
        }
        let view = BoardView::new(
            DEFAULT_PARTITION,
            DEFAULT_REGION,
            account,
            &input.view_path,
            input.name,
            project.hrn().clone(),
            input.source_id.clone(),
        )?;
        self.store.insert_view(view.clone()).map_err(|error| {
            let outcome = match &error {
                StoreError::Conflict(_) => "conflict",
                StoreError::Poisoned => "error",
            };
            self.record(
                "register_view",
                context,
                Some(input.source_id.clone()),
                outcome,
            );
            ScopeError::from(error)
        })?;
        self.record(
            "register_view",
            context,
            Some(input.source_id.clone()),
            "allowed",
        );
        Ok(view)
    }

    /// Selects a project scope in the verified account.
    ///
    /// The account of the HRN is compared with the verified principal account
    /// before any lookup. A mismatch and an absent project both return
    /// `NotFound`.
    pub fn select_project(
        &self,
        context: &VerifiedContext,
        project_hrn: &Hrn,
    ) -> Result<ScopeSelection, ScopeError> {
        let account = context.account().as_str();
        if project_hrn.account() != account {
            self.record("select_project", context, None, "not_found");
            return Err(ScopeError::NotFound);
        }
        if project_hrn.service() != HRN_SERVICE || project_hrn.resource_type() != HRN_PROJECT_TYPE {
            self.record("select_project", context, None, "error");
            return Err(ScopeError::InvalidInput(
                "not a Boards project HRN".to_string(),
            ));
        }
        let project = match self.store.project(account, project_hrn)? {
            Some(project) => project,
            None => {
                self.record("select_project", context, None, "not_found");
                return Err(ScopeError::NotFound);
            }
        };
        if project.account() != account {
            self.record("select_project", context, None, "not_found");
            return Err(ScopeError::NotFound);
        }
        let source = match self.store.source(account, project.owner_source())? {
            Some(source) if source.account() == account => source,
            _ => {
                self.record(
                    "select_project",
                    context,
                    Some(project.owner_source().clone()),
                    "error",
                );
                return Err(ScopeError::Storage(
                    "project owning source is missing".to_string(),
                ));
            }
        };
        let views = self
            .store
            .list_views(account)?
            .into_iter()
            .filter(|view| view.project_hrn() == project.hrn())
            .collect();
        self.record(
            "select_project",
            context,
            Some(source.source_id().clone()),
            "allowed",
        );
        Ok(ScopeSelection {
            project,
            source,
            views,
        })
    }

    /// Selects a task source by stable sourceId inside the verified account.
    pub fn select_source(
        &self,
        context: &VerifiedContext,
        source_id: &SourceId,
    ) -> Result<BacklogSource, ScopeError> {
        let account = context.account().as_str();
        let source = match self.store.source(account, source_id)? {
            Some(source) if source.account() == account => source,
            _ => {
                self.record(
                    "select_source",
                    context,
                    Some(source_id.clone()),
                    "not_found",
                );
                return Err(ScopeError::NotFound);
            }
        };
        self.record(
            "select_source",
            context,
            Some(source.source_id().clone()),
            "allowed",
        );
        Ok(source)
    }

    /// Selects a task source by its canonical HRN.
    ///
    /// The account of the HRN is compared with the verified principal account
    /// before any lookup; mismatches return `NotFound`.
    pub fn select_source_hrn(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
    ) -> Result<BacklogSource, ScopeError> {
        let account = context.account().as_str();
        let audit_source = SourceId::new(source_hrn.resource_path()).ok();
        if source_hrn.account() != account {
            self.record("select_source", context, audit_source, "not_found");
            return Err(ScopeError::NotFound);
        }
        if source_hrn.service() != HRN_SERVICE
            || source_hrn.resource_type() != HRN_BACKLOG_SOURCE_TYPE
        {
            self.record("select_source", context, audit_source, "error");
            return Err(ScopeError::InvalidInput(
                "not a Boards backlog source HRN".to_string(),
            ));
        }
        let source_id = SourceId::new(source_hrn.resource_path())?;
        let source = match self.store.source(account, &source_id)? {
            Some(source) if source.account() == account && source.hrn() == source_hrn => source,
            _ => {
                self.record("select_source", context, Some(source_id), "not_found");
                return Err(ScopeError::NotFound);
            }
        };
        self.record(
            "select_source",
            context,
            Some(source.source_id().clone()),
            "allowed",
        );
        Ok(source)
    }

    /// Lists the task sources of the verified account. Views are never
    /// included, mirroring the store contract.
    pub fn list_sources(
        &self,
        context: &VerifiedContext,
    ) -> Result<Vec<BacklogSource>, ScopeError> {
        let account = context.account().as_str();
        let sources = self.store.list_sources(account)?;
        Ok(sources
            .into_iter()
            .filter(|source| source.account() == account)
            .collect())
    }

    /// Finds the project HRN owning one source inside the verified
    /// account, if a project is registered for it. Used by the hosted
    /// use cases to build trusted scopes from registry data only.
    pub fn find_project_hrn_for_source(
        &self,
        context: &VerifiedContext,
        source_id: &SourceId,
    ) -> Result<Option<Hrn>, ScopeError> {
        let account = context.account().as_str();
        let projects = self.store.list_projects(account)?;
        Ok(projects
            .into_iter()
            .find(|project| project.account() == account && project.owner_source() == source_id)
            .map(|project| project.hrn().clone()))
    }

    /// Resolves a work-item reference after checking the HRN account matches
    /// the verified account. Cross-account references return `NotFound`.
    pub fn resolve_work_item(
        &self,
        context: &VerifiedContext,
        item: &WorkItemRef,
    ) -> Result<WorkItemRef, ScopeError> {
        if item.account() != context.account().as_str() {
            self.record("resolve_work_item", context, None, "not_found");
            return Err(ScopeError::NotFound);
        }
        self.record("resolve_work_item", context, None, "allowed");
        Ok(item.clone())
    }
}
