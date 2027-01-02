//! Hosted interface entry points over the verified-principal boundary.
//!
//! HTTP, MCP, remote CLI and background jobs all obtain a
//! [`VerifiedContext`] through the published `PrincipalAuthenticator` port
//! and `verify_principal`. The tenant used by use cases is derived from that
//! context; headers, assignees, claims, payload account hints and client
//! references never change belonging.

pub mod change_ui;
pub mod editor;
pub mod http;
pub mod jobs;
pub mod local_api;
pub mod mcp;
pub mod personal_remotes;
pub mod projects_ui;
pub mod remote_cli;
pub mod remote_discovery;
#[cfg(feature = "hosted-postgres")]
pub mod sync_http;
pub mod web_assets;
mod web_chunks;

use std::fmt;

use hodei_authz::{verify_principal, Credentials, PrincipalAuthenticator, VerifiedContext};
use hodei_boards_core::{BacklogSource, SourceId, WorkItemRef};
use hodei_hrn::Hrn;

use crate::registry::{RegistryService, ScopeError, ScopeSelection};

/// Failure surfaced by a hosted interface entry point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterfaceError {
    /// Credentials were missing or rejected by the authenticator.
    Unauthenticated,
    /// The registry use case failed (including non-revealing `NotFound`).
    Scope(ScopeError),
}

impl fmt::Display for InterfaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthenticated => f.write_str("unauthenticated"),
            Self::Scope(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for InterfaceError {}

impl From<ScopeError> for InterfaceError {
    fn from(error: ScopeError) -> Self {
        Self::Scope(error)
    }
}

/// Scope request shared by hosted interface entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeRequest {
    /// Select a project by its canonical HRN.
    SelectProject {
        /// Canonical project HRN supplied by the caller as a reference.
        project_hrn: String,
    },
    /// Select a task source by its stable sourceId.
    SelectSource {
        /// Stable source identifier.
        source_id: String,
    },
    /// Resolve a work item by its canonical HRN.
    ResolveWorkItem {
        /// Canonical work item HRN supplied by the caller as a reference.
        work_item_hrn: String,
    },
}

/// Result of resolving a scope request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeResolution {
    /// Selected project scope.
    Project(ScopeSelection),
    /// Selected task source.
    Source(BacklogSource),
    /// Resolved work item.
    WorkItem(WorkItemRef),
}

impl ScopeRequest {
    /// Executes the request against the registry with the verified context.
    pub fn execute(
        &self,
        registry: &RegistryService,
        context: &VerifiedContext,
    ) -> Result<ScopeResolution, ScopeError> {
        match self {
            Self::SelectProject { project_hrn } => {
                let hrn: Hrn = project_hrn
                    .parse()
                    .map_err(|_| ScopeError::InvalidInput("project HRN".to_string()))?;
                registry
                    .select_project(context, &hrn)
                    .map(ScopeResolution::Project)
            }
            Self::SelectSource { source_id } => {
                let source_id = SourceId::new(source_id.clone())?;
                registry
                    .select_source(context, &source_id)
                    .map(ScopeResolution::Source)
            }
            Self::ResolveWorkItem { work_item_hrn } => {
                let item = WorkItemRef::parse(work_item_hrn)
                    .map_err(|_| ScopeError::InvalidInput("work item HRN".to_string()))?;
                registry
                    .resolve_work_item(context, &item)
                    .map(ScopeResolution::WorkItem)
            }
        }
    }
}

/// Verifies credentials through the supplied authenticator port.
pub(crate) async fn authenticate(
    authenticator: &dyn PrincipalAuthenticator,
    credentials: &Credentials,
) -> Result<VerifiedContext, InterfaceError> {
    let principal = verify_principal(authenticator, credentials)
        .await
        .map_err(|_| InterfaceError::Unauthenticated)?;
    Ok(VerifiedContext::from_principal(principal))
}
