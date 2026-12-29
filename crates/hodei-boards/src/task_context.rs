//! Context capsule use cases shared by CLI, MCP, local API and TUI
//! (HDB-30 / AG-02).
//!
//! The adapter collects authorized data once and delegates every rule
//! (identity, manifest, budget, checkpoint/delta, trust labelling and
//! resource roles) to the pure builder in hodei-boards-core. Local and
//! hosted profiles share this assembly so the same versioned DTO and
//! the same omissions reach agents and people.
//!
//! Visibility is enforced by the caller before assembly: the hosted
//! path only passes the task and dependencies visible to the verified
//! principal, and counts withheld blockers anonymously. Task text is
//! never consulted to widen authority or handoff permissions.
//!
//! Split in HDB-187 by reason to change into private
//! submodules: `load` (reading project and task files),
//! `authorize` (identity, authority block, evidence presentation
//! and hosted citation masking), `capsule` (authorized capsule
//! assembly), `render` (plain-text presentation of the same
//! DTOs) and `bootstrap` (agent bootstrap composition). This
//! facade keeps every original path, shared type and the
//! `local_context_plain` coordination; CLI, MCP, local API and
//! TUI keep consuming this surface unchanged.

use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{
    ContextBuildError, ContextBuildOptions, ContextCheckpoint, ContextCitation,
    ContextSourceRevisions, EvidenceRecord, BUDGET_UNIT, DEFAULT_BUDGET_BYTES,
    DEFAULT_CHECKPOINT_MAX_AGE_SECS,
};

mod authorize;
mod bootstrap;
mod capsule;
mod load;
mod render;

pub use authorize::hosted_documentation_citations;
pub use bootstrap::{
    bootstrap_error_document, build_bootstrap_local, BootstrapAdapterError, BootstrapRequestParams,
};
pub use capsule::{
    build_authorized_capsule, build_hosted, build_local, build_local_with_evidence,
    citations_resources,
};
pub use load::{
    config_revision, default_source_id, project_identifier, repository_revision, task_citations,
    task_file_bytes,
};
pub use render::{render_plain, render_plain_bootstrap};

/// Account boundary used by the local single-user profile.
pub const LOCAL_ACCOUNT: &str = "local";
/// Policy revision declared by the local profile.
pub const LOCAL_POLICY_REVISION: &str = "local-profile@1";
/// Policy schema declared by the local profile.
pub const LOCAL_POLICY_SCHEMA: &str = "local-profile";
/// Subject declared by the local profile.
pub const LOCAL_SUBJECT: &str = "local-profile";

/// Typed failure of a context capsule request at the application seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskContextError {
    /// The task does not exist or is withheld from this requester.
    NotFound,
    /// The pure builder refused the request.
    Build(ContextBuildError),
    /// Authorized context could not be read.
    Io(String),
}

impl std::fmt::Display for TaskContextError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("task not found"),
            Self::Build(error) => error.fmt(f),
            Self::Io(message) => write!(f, "context source unavailable: {message}"),
        }
    }
}

impl std::error::Error for TaskContextError {}

impl From<ContextBuildError> for TaskContextError {
    fn from(error: ContextBuildError) -> Self {
        Self::Build(error)
    }
}

/// Parameters of one capsule request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextRequestParams {
    /// Requested task identifier.
    pub task_id: String,
    /// Explicit budget in the declared unit.
    pub budget: u32,
    /// Optional incremental checkpoint.
    pub checkpoint: Option<ContextCheckpoint>,
    /// Current instant, Unix seconds.
    pub now_unix: i64,
    /// Maximum accepted checkpoint age, seconds.
    pub max_checkpoint_age_secs: i64,
}

impl ContextRequestParams {
    /// Default request for one task at an explicit instant.
    #[must_use]
    pub fn new(task_id: impl Into<String>, now_unix: i64) -> Self {
        Self {
            task_id: task_id.into(),
            budget: DEFAULT_BUDGET_BYTES,
            checkpoint: None,
            now_unix,
            max_checkpoint_age_secs: DEFAULT_CHECKPOINT_MAX_AGE_SECS,
        }
    }

    /// Builds the pure builder options for this request.
    #[must_use]
    pub fn build_options(&self) -> ContextBuildOptions {
        ContextBuildOptions {
            budget: self.budget,
            checkpoint: self.checkpoint.clone(),
            now_unix: self.now_unix,
            max_checkpoint_age_secs: self.max_checkpoint_age_secs,
        }
    }
}

/// Trusted authority source used to build the authority block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextAuthorityProfile {
    /// Local single-user profile.
    Local,
    /// Hosted profile over a verified principal and effective bundle.
    Hosted {
        /// Verified principal subject.
        subject: String,
        /// Effective policy bundle revision.
        policy_revision: String,
        /// Declared policy schema.
        policy_schema: String,
        /// Number of policies in the effective bundle.
        policy_count: usize,
    },
}

/// Authorized context assembled by an adapter before pure building.
#[derive(Debug, Clone)]
pub struct AuthorizedContextInput {
    /// Trusted account boundary (hosted) or default local account.
    pub account: String,
    /// Trusted default source identifier.
    pub source_id: String,
    /// Project identifier for the project HRN, when bound.
    pub project_id: Option<String>,
    /// Trusted authority profile.
    pub profile: ContextAuthorityProfile,
    /// Task to describe.
    pub task: Task,
    /// Exact task file bytes observed by the adapter.
    pub task_bytes: Vec<u8>,
    /// Tasks the requester is authorized to see.
    pub authorized_tasks: Vec<Task>,
    /// Evidence records of the visible task.
    pub evidence_records: Vec<EvidenceRecord>,
    /// Revision of the configuration file or absent marker.
    pub config_revision: String,
    /// Citations collected from the task data.
    pub citations: Vec<ContextCitation>,
    /// Terminal status configured for the project, when any.
    pub terminal_status: Option<String>,
    /// Whether visibility is enforced (hosted profile).
    pub hosted: bool,
    /// Git HEAD SHA, when available.
    pub git_revision: Option<String>,
    /// Git working tree dirty flag, when available.
    pub git_dirty: Option<bool>,
    /// Additional external generations/sources composed in the manifest.
    pub external_generations: Vec<ContextSourceRevisions>,
}

/// Renders the local capsule, or its structured error, as plain text
/// for terminal surfaces using the same DTO as every other surface.
#[must_use]
pub fn local_context_plain(project: &ProjectContext, request: &ContextRequestParams) -> String {
    match build_local(project, request) {
        Ok(capsule) => render_plain(&capsule),
        Err(error) => match error_document(&error) {
            Some(document) => {
                let mut out = format!("error: {}\nmessage: {}\n", document.code, document.message);
                if let Some(minimum) = document.minimum_budget {
                    out.push_str(&format!(
                        "minimumBudget: {minimum} {} ({})\n",
                        document.unit.as_deref().unwrap_or(""),
                        document.counter.as_deref().unwrap_or("")
                    ));
                }
                if let Some(hrn) = &document.task_hrn {
                    out.push_str(&format!("task: {hrn}\n"));
                }
                out
            }
            None => format!("error: {error}\n"),
        },
    }
}

/// Returns the structured error document when the failure is a builder
/// error (budget or checkpoint); NotFound stays a plain absence.
#[must_use]
pub fn error_document(error: &TaskContextError) -> Option<hodei_boards_core::ContextErrorDocument> {
    match error {
        TaskContextError::Build(build_error) => Some(build_error.to_document()),
        _ => None,
    }
}

/// Helper used by surfaces to report the declared budget unit in errors.
#[must_use]
pub const fn budget_unit() -> &'static str {
    BUDGET_UNIT
}
