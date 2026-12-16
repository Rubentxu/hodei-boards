//! Background-job hosted entry point.
//!
//! A background job runs under an authenticated service principal obtained
//! through the same `PrincipalAuthenticator` port. A requester-supplied
//! account hint in the job payload is ignored.

use hodei_authz::{Credentials, PrincipalAuthenticator};

use super::{authenticate, InterfaceError, ScopeRequest, ScopeResolution};
use crate::registry::RegistryService;

/// One unit of background work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundJob {
    /// Job identifier for logs and audit correlation.
    pub job_id: String,
    /// Requested scope resolution.
    pub request: ScopeRequest,
    /// Requester-supplied account hint in the payload. Never used as identity.
    pub payload_account: Option<String>,
}

/// Authenticates the job's service principal and executes the job.
pub async fn run_job(
    authenticator: &dyn PrincipalAuthenticator,
    credentials: &Credentials,
    registry: &RegistryService,
    job: BackgroundJob,
) -> Result<ScopeResolution, InterfaceError> {
    let _ignored_job_id = &job.job_id;
    let _ignored_payload_account = &job.payload_account;
    let context = authenticate(authenticator, credentials).await?;
    job.request
        .execute(registry, &context)
        .map_err(InterfaceError::Scope)
}
