//! Agent bootstrap composition (HDB-187 split): scope,
//! authority, configuration references, effective permissions,
//! skill verdicts and the optional task reference, built
//! through the shared capsule builder. Plain presentation of
//! the result lives in `render`.

use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::{
    build_bootstrap, context_hrn, AgentBootstrap, BootstrapBuildError, BootstrapCheckout,
    BootstrapConfiguration, BootstrapErrorDocument, BootstrapInput, BootstrapPermission,
    BootstrapScope, BootstrapTaskReference, ContextBuildError, ContextCapsule, SkillCandidate,
    DEFAULT_BUDGET_BYTES,
};

use super::authorize::authority_block_for;
use super::capsule::build_local;
use super::load::{config_revision, default_source_id, git_head_and_dirty, project_identifier};
use super::{
    ContextAuthorityProfile, ContextRequestParams, TaskContextError, LOCAL_ACCOUNT,
    LOCAL_POLICY_REVISION, LOCAL_POLICY_SCHEMA, LOCAL_SUBJECT,
};

/// Parameters of one agent bootstrap request (HDB-87 / DIST-AG2).
///
/// The presented permission is a local ceiling, never a grant: the
/// effective set is the serving profile gate intersected with it,
/// computed through the same discovery rules every surface uses.
/// Requested skill identifiers are local asks; the bootstrap
/// verdicts each one and installs nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BootstrapRequestParams {
    /// Optional task the bootstrap references by versioned capsule.
    pub task_id: Option<String>,
    /// Explicit budget in the declared unit.
    pub budget: u32,
    /// Permission ceiling presented by the caller.
    pub presented: Option<crate::capabilities::Permission>,
    /// Requested catalog version.
    pub catalog_version: u32,
    /// Skill identifiers a local rule asks about.
    pub requested_skill_ids: Vec<String>,
    /// Current instant, Unix seconds (capsule construction).
    pub now_unix: i64,
}

impl BootstrapRequestParams {
    /// Default request at an explicit instant: full local set, the
    /// current catalog version and the default budget.
    #[must_use]
    pub fn new(now_unix: i64) -> Self {
        Self {
            task_id: None,
            budget: DEFAULT_BUDGET_BYTES,
            presented: None,
            catalog_version: crate::capabilities::CATALOG_SCHEMA_VERSION,
            requested_skill_ids: Vec::new(),
            now_unix,
        }
    }
}

/// Typed failure of an agent bootstrap request at the application seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootstrapAdapterError {
    /// The referenced task does not exist.
    NotFound,
    /// No project scope could be selected for this checkout.
    Scope(String),
    /// The pure builder refused the request.
    Build(BootstrapBuildError),
    /// Authorized context could not be read.
    Io(String),
}

impl std::fmt::Display for BootstrapAdapterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("task not found"),
            Self::Scope(message) => write!(f, "bootstrap scope unavailable: {message}"),
            Self::Build(error) => error.fmt(f),
            Self::Io(message) => write!(f, "context source unavailable: {message}"),
        }
    }
}

impl std::error::Error for BootstrapAdapterError {}

impl From<BootstrapBuildError> for BootstrapAdapterError {
    fn from(error: BootstrapBuildError) -> Self {
        Self::Build(error)
    }
}

/// Returns the structured error document when the failure is a
/// builder error (budget or invalid scope); other failures stay
/// plain absences or IO errors.
#[must_use]
pub fn bootstrap_error_document(error: &BootstrapAdapterError) -> Option<BootstrapErrorDocument> {
    match error {
        BootstrapAdapterError::Build(build_error) => Some(build_error.to_document()),
        _ => None,
    }
}

fn bootstrap_permission(permission: crate::capabilities::Permission) -> BootstrapPermission {
    match permission {
        crate::capabilities::Permission::Read => BootstrapPermission::Read,
        crate::capabilities::Permission::Write => BootstrapPermission::Write,
    }
}

/// Maps the versioned capability catalog onto skill candidates for
/// one surface. References only: no skill body is ever read here.
fn skill_candidates(surface: crate::capabilities::Surface) -> Vec<SkillCandidate> {
    crate::capabilities::catalog()
        .iter()
        .map(|capability| {
            let handle = match surface {
                crate::capabilities::Surface::Cli => {
                    capability.cli.map(|handle| handle.command.to_string())
                }
                crate::capabilities::Surface::Mcp => capability.mcp_tool.map(str::to_string),
                crate::capabilities::Surface::WebMcp => capability.webmcp_tool.map(str::to_string),
            };
            SkillCandidate {
                id: capability.id.to_string(),
                title: capability.title.clone(),
                permission: bootstrap_permission(capability.permission),
                effects: capability.effects.to_string(),
                handle,
            }
        })
        .collect()
}

fn capsule_task_revision(capsule: &ContextCapsule) -> Option<String> {
    capsule
        .manifest
        .sources
        .iter()
        .find(|source| source.source_id == capsule.identity.source_id)?
        .revisions
        .iter()
        .find(|revision| revision.kind == "task")
        .map(|revision| revision.value.clone())
}

/// Builds the versioned task reference through the shared capsule
/// use case, under the same explicit budget. A capsule whose
/// mandatory block does not fit becomes a budget-insufficient
/// reference naming its minimum, never a truncated capsule.
fn bootstrap_task_reference(
    project: &ProjectContext,
    params: &BootstrapRequestParams,
) -> Result<Option<BootstrapTaskReference>, BootstrapAdapterError> {
    let Some(task_id) = &params.task_id else {
        return Ok(None);
    };
    let mut request = ContextRequestParams::new(task_id.clone(), params.now_unix);
    request.budget = params.budget;
    match build_local(project, &request) {
        Ok(capsule) => Ok(Some(BootstrapTaskReference {
            id: capsule.identity.task_id.clone(),
            hrn: capsule.identity.task_hrn.clone(),
            status: "ready".to_string(),
            revision: capsule_task_revision(&capsule),
            incarnation: capsule.identity.incarnation.clone(),
            capsule_id: Some(capsule.capsule_id.clone()),
            capsule_schema_version: Some(capsule.schema_version.clone()),
            content_digest: Some(capsule.provenance.content_digest.clone()),
            manifest_digest: Some(capsule.provenance.manifest_digest.clone()),
            minimum_budget: Some(capsule.budget.mandatory_minimum),
            criteria_count: Some(
                u32::try_from(capsule.data.acceptance_criteria.len()).unwrap_or(u32::MAX),
            ),
            decisive_blockers: Some(
                u32::try_from(capsule.data.blockers.decisive.len()).unwrap_or(u32::MAX),
            ),
            withheld_blockers: Some(capsule.data.blockers.withheld),
            capsule_omissions: capsule.omissions.clone(),
        })),
        Err(TaskContextError::NotFound) => Err(BootstrapAdapterError::NotFound),
        Err(TaskContextError::Build(ContextBuildError::BudgetInsufficient(error))) => {
            Ok(Some(BootstrapTaskReference {
                id: task_id.clone(),
                hrn: error.task_hrn.clone(),
                status: "budget-insufficient".to_string(),
                revision: None,
                incarnation: None,
                capsule_id: None,
                capsule_schema_version: None,
                content_digest: None,
                manifest_digest: None,
                minimum_budget: Some(error.minimum_budget),
                criteria_count: None,
                decisive_blockers: None,
                withheld_blockers: None,
                capsule_omissions: Vec::new(),
            }))
        }
        Err(TaskContextError::Build(other)) => Err(BootstrapAdapterError::Io(other.to_string())),
        Err(TaskContextError::Io(message)) => Err(BootstrapAdapterError::Io(message)),
    }
}

fn path_string(path: &Option<std::path::PathBuf>) -> Option<String> {
    path.as_ref().map(|value| value.display().to_string())
}

/// Builds the local agent bootstrap of an opened project for one
/// surface (HDB-87 / DIST-AG2).
///
/// Scope comes from the same project-resolution explanation the CLI
/// `context explain` reports: the selected candidate for this
/// project root carries instance, tenant, project and source, its
/// repository facts and its Git-resolved checkout, so an agent
/// starting in any subdirectory of the opened project resolves the
/// identical scope on CLI and MCP. Skill candidates come from the
/// published capability catalog (no second catalog), effective
/// permissions from the profile gate intersected with the
/// presented ceiling through the discovery rules, and the optional
/// task reference from the shared capsule builder. Nothing is
/// written and no skill is installed.
///
/// # Errors
///
/// Returns `NotFound` for an unknown task, `Scope` when no
/// candidate is selected, the builder failure for budget or scope
/// rejections, and `Io` when resolution or context files cannot be
/// read.
pub fn build_bootstrap_local(
    project: &ProjectContext,
    surface: crate::capabilities::Surface,
    params: &BootstrapRequestParams,
) -> Result<AgentBootstrap, BootstrapAdapterError> {
    let explanation = hodei_boards_backlog::project::explain_project_resolution(&project.root)
        .map_err(|error| BootstrapAdapterError::Io(error.to_string()))?;
    let candidate = explanation
        .candidates
        .iter()
        .find(|entry| entry.selected)
        .ok_or_else(|| {
            BootstrapAdapterError::Scope("no project is selected for this checkout".to_string())
        })?;

    let profile = crate::capabilities::current_profile();
    let mut discovery = crate::capabilities::DiscoveryRequest::new(profile);
    discovery.presented = params.presented;
    discovery.surface = Some(surface);
    discovery.version = params.catalog_version;
    let effective_permissions: Vec<BootstrapPermission> = discovery
        .effective_permissions()
        .iter()
        .map(|permission| bootstrap_permission(*permission))
        .collect();

    let source_id = default_source_id(project);
    let authority_source_hrn = context_hrn(LOCAL_ACCOUNT, "BacklogSource", &source_id).ok_or(
        BootstrapAdapterError::Build(BootstrapBuildError::InvalidScope),
    )?;
    // Local surfaces carry no verified principal; in hosted mode
    // the profile label is honest while the gate above already
    // emptied the effective set, so every skill verdicts denied.
    let authority_profile = match profile {
        crate::capabilities::Profile::Local => ContextAuthorityProfile::Local,
        crate::capabilities::Profile::Hosted => ContextAuthorityProfile::Hosted {
            subject: LOCAL_SUBJECT.to_string(),
            policy_revision: LOCAL_POLICY_REVISION.to_string(),
            policy_schema: LOCAL_POLICY_SCHEMA.to_string(),
            policy_count: 0,
        },
    };
    let authority = authority_block_for(
        LOCAL_ACCOUNT,
        project_identifier(project).as_deref(),
        &authority_profile,
        &authority_source_hrn,
    );

    // The scope block is the CTX3 resolution vocabulary (tenant
    // account from the association); the authority block keeps the
    // capsule profile vocabulary, exactly as `context <id>` reports
    // it today. Both surfaces share this composition.
    let scope = BootstrapScope {
        instance: candidate.instance.clone(),
        tenant: candidate.tenant.clone(),
        project: candidate.project.clone(),
        source: candidate.source.clone(),
        origin: candidate.origin.as_str().to_string(),
        project_hrn: context_hrn(&candidate.tenant, "Project", &candidate.project),
        source_hrn: context_hrn(&candidate.tenant, "BacklogSource", &candidate.source)
            .unwrap_or_else(|| authority_source_hrn.clone()),
    };
    let (git_revision, git_dirty) = git_head_and_dirty(&project.root);
    let configuration = BootstrapConfiguration {
        config_revision: config_revision(project),
        project_name: project.config.project_name.clone(),
        backlog_path: candidate.backlog_path.clone(),
        checkout: BootstrapCheckout {
            worktree_root: path_string(&candidate.checkout.worktree_root),
            git_dir: path_string(&candidate.checkout.git_dir),
            common_dir: path_string(&candidate.checkout.common_dir),
            head_ref: candidate.checkout.head_ref.clone(),
            branch: candidate.checkout.branch.clone(),
            detached: candidate.checkout.detached,
        },
        git_revision,
        git_dirty,
        declared_repository: candidate.repository.declared_repository.clone(),
        repository_matches: candidate.repository.repository_matches,
    };

    let input = BootstrapInput {
        scope,
        authority,
        configuration,
        effective_permissions,
        catalog_version: crate::capabilities::CATALOG_SCHEMA_VERSION,
        requested_version: params.catalog_version,
        candidates: skill_candidates(surface),
        requested_skill_ids: params.requested_skill_ids.clone(),
        task: bootstrap_task_reference(project, params)?,
        budget: params.budget,
    };
    build_bootstrap(&input).map_err(BootstrapAdapterError::Build)
}
