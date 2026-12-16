//! Remote-CLI hosted entry point.
//!
//! A remote CLI invocation carries credentials obtained by the transport and a
//! command. A legacy client-supplied `--account` flag is ignored: the tenant
//! is derived from the verified context.

use hodei_authz::{Credentials, PrincipalAuthenticator};

use super::{authenticate, InterfaceError, ScopeRequest, ScopeResolution};
use crate::registry::RegistryService;

/// One invocation received by the remote CLI surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteInvocation {
    /// Requested scope resolution.
    pub request: ScopeRequest,
    /// Client-supplied `--account` flag. Never used as identity.
    pub account_flag: Option<String>,
}

/// Authenticates the caller and executes one remote CLI invocation.
pub async fn run(
    authenticator: &dyn PrincipalAuthenticator,
    credentials: &Credentials,
    registry: &RegistryService,
    invocation: RemoteInvocation,
) -> Result<ScopeResolution, InterfaceError> {
    let _ignored_account_flag = &invocation.account_flag;
    let context = authenticate(authenticator, credentials).await?;
    invocation
        .request
        .execute(registry, &context)
        .map_err(InterfaceError::Scope)
}
