//! MCP-style hosted entry point.
//!
//! The transport supplies credentials through the `PrincipalAuthenticator`
//! port; the tool call may carry client hints (requested account, assignee,
//! claim) that are deliberately ignored for identity and tenant derivation.

use hodei_authz::{Credentials, PrincipalAuthenticator};

use super::{authenticate, InterfaceError, ScopeRequest, ScopeResolution};
use crate::registry::RegistryService;

/// Tool call received over MCP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    /// Requested scope resolution.
    pub request: ScopeRequest,
    /// Client-supplied account hint. Never used as identity.
    pub requested_account: Option<String>,
    /// Client-supplied assignee. Never used as identity.
    pub assignee: Option<String>,
    /// Client-supplied claim reference. Never used as identity.
    pub claim: Option<String>,
}

/// Authenticates the caller and executes one MCP tool call.
///
/// `requested_account`, `assignee` and `claim` are intentionally unused:
/// the actor and tenant come only from the verified context.
pub async fn call_tool(
    authenticator: &dyn PrincipalAuthenticator,
    credentials: &Credentials,
    registry: &RegistryService,
    call: ToolCall,
) -> Result<ScopeResolution, InterfaceError> {
    let _ignored_client_hints = (&call.requested_account, &call.assignee, &call.claim);
    let context = authenticate(authenticator, credentials).await?;
    call.request
        .execute(registry, &context)
        .map_err(InterfaceError::Scope)
}
