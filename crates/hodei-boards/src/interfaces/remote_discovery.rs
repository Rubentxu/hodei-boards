//! Versioned discovery document of the team server (HDB-387).
//!
//! `GET /.well-known/hodei-boards` answers on the public team
//! router before any authorization layer: discovery is the
//! pre-login handshake, so it must work without credentials —
//! and, by the same token, it must enumerate nothing private.
//! The anonymous document advertises only versions and surfaces
//! (protocol/API/sync/MCP): no account, project or source names.
//!
//! When the caller presents a bearer credential the document is
//! still answered (200, never 401: an invalid credential simply
//! establishes no identity), but the space list then contains
//! the one served space, and only when the verified principal
//! passes the same `ReadProject` decision the hosted project
//! route applies. A credential that authenticates but is not
//! authorized for the served project yields `authenticated:
//! true` with an empty space list — the caller learns it is
//! known, never what it may not see.

use std::sync::Arc;

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use hodei_authz::{Credentials, PrincipalAuthenticator};
use hodei_hrn::Hrn;
use serde_json::{json, Value};

use super::authenticate;
use super::remote_cli::{DISCOVERY_KIND, DISCOVERY_PATH, DISCOVERY_SCHEMA_VERSION};
use crate::authz::ACTION_READ_PROJECT;
use crate::hosted::{HostedAuthorizer, TrustedScope};
use crate::team_server::PROTOCOL_VERSION;

/// Dependencies of the discovery handler: the same
/// authenticator and Cedar authorizer the hosted routes use,
/// plus the one space this process serves.
#[derive(Clone)]
pub struct DiscoveryState {
    authenticator: Arc<dyn PrincipalAuthenticator>,
    authorizer: Arc<HostedAuthorizer>,
    scope: TrustedScope,
    project_hrn: Hrn,
    source_hrn: Hrn,
    code_mode_enabled: bool,
    claims_provider: Option<&'static str>,
}

impl DiscoveryState {
    /// Builds the handler state from the composed team's trusted
    /// configuration (never from request data). The served space
    /// segments are derived from these HRNs, so the state cannot
    /// disagree with the identities it authorizes against.
    #[must_use]
    pub fn new(
        authenticator: Arc<dyn PrincipalAuthenticator>,
        authorizer: Arc<HostedAuthorizer>,
        scope: TrustedScope,
        project_hrn: Hrn,
        source_hrn: Hrn,
        code_mode_enabled: bool,
    ) -> Self {
        Self {
            authenticator,
            authorizer,
            scope,
            project_hrn,
            source_hrn,
            code_mode_enabled,
            claims_provider: None,
        }
    }

    /// Names the claim provider actually composed in this process
    /// (`hosted-sql` for the PostgreSQL journal provider), or
    /// `None` when no claim provider is composed and reservation
    /// writes refuse instead of falling back. The label is a
    /// capability fact about this process, never a secret or a
    /// private space name, so the anonymous document may carry it.
    #[must_use]
    pub fn with_claims_provider(mut self, provider: Option<&'static str>) -> Self {
        self.claims_provider = provider;
        self
    }
}

/// Builds the discovery router mounted on the team public router.
pub fn router(state: DiscoveryState) -> Router {
    Router::new()
        .route(DISCOVERY_PATH, get(handle))
        .with_state(state)
}

/// Builds the discovery document. Every route named here is one
/// the composed team routers actually serve; `sync.operations`
/// names the remote-client operations over that HTTP contract,
/// not a separate sync protocol.
#[must_use]
pub fn discovery_document(
    authenticated: bool,
    spaces: Vec<Value>,
    code_mode_enabled: bool,
    claims_provider: Option<&str>,
) -> Value {
    json!({
        "kind": DISCOVERY_KIND,
        "schemaVersion": DISCOVERY_SCHEMA_VERSION,
        "protocolVersion": PROTOCOL_VERSION,
        "authenticated": authenticated,
        "spaces": spaces,
        "api": {
            "protocol": PROTOCOL_VERSION,
            "routes": [
                "GET /.well-known/hodei-boards",
                "GET /projects/{account}/{project}",
                "GET /sources/{account}/{source}",
                "GET /sources/{account}/{source}/tasks",
                "GET /sources/{account}/{source}/search",
                "GET /sources/{account}/{source}/export",
                "GET /sources/{account}/{source}/events",
                "GET /sources/{account}/{source}/diagnostics",
                "PATCH /sources/{account}/{source}/items/{item}",
                "GET /work-items/{account}/{path}",
                "GET /api/tasks",
                "POST /api/tasks",
                "GET /api/tasks/{id}",
                "PUT /api/tasks/{id}"
            ],
            "codeModeEnabled": code_mode_enabled
        },
        "sync": {
            "contract": "team-server-http",
            "operations": ["probe", "task.create", "task.view", "task.list"]
        },
        "mcp": {
            "transport": "streamable-http",
            "path": "/mcp/{account}/{project}",
            "enabled": true
        },
        "claims": {
            "provider": claims_provider,
            "singleWriter": claims_provider.is_some(),
            "fencing": if claims_provider.is_some() {
                "writer-lease-generation"
            } else {
                "unavailable"
            }
        }
    })
}

/// Extracts the bearer token of the `Authorization` header, when
/// one is presented in the `Bearer <token>` shape.
fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = raw.split_once(' ')?;
    if scheme.eq_ignore_ascii_case("bearer") && !token.trim().is_empty() {
        Some(token.trim().to_string())
    } else {
        None
    }
}

async fn handle(State(state): State<DiscoveryState>, headers: HeaderMap) -> Response {
    let mut authenticated = false;
    let mut spaces = Vec::new();
    if let Some(token) = bearer_token(&headers) {
        if let Ok(context) =
            authenticate(state.authenticator.as_ref(), &Credentials::bearer(token)).await
        {
            authenticated = true;
            if state.authorizer.can(
                &context,
                ACTION_READ_PROJECT,
                &state.scope,
                &state.project_hrn,
            ) {
                spaces.push(json!({
                    "account": state.project_hrn.account(),
                    "project": state.project_hrn.resource_path(),
                    "source": state.source_hrn.resource_path(),
                }));
            }
        }
    }
    let document = discovery_document(
        authenticated,
        spaces,
        state.code_mode_enabled,
        state.claims_provider,
    );
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        document.to_string(),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anonymous_document_enumerates_no_space() {
        let document = discovery_document(false, Vec::new(), false, None);
        assert_eq!(document["kind"], DISCOVERY_KIND);
        assert_eq!(document["schemaVersion"], DISCOVERY_SCHEMA_VERSION);
        assert_eq!(document["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(document["authenticated"], false);
        assert_eq!(document["spaces"], json!([]));
        let text = document.to_string();
        for private in ["acme", "proj-main", "src-main"] {
            assert!(
                !text.contains(private),
                "anonymous discovery must not name {private}: {text}"
            );
        }
        // The advertised surfaces are versions and paths, not data.
        assert_eq!(document["mcp"]["path"], "/mcp/{account}/{project}");
        assert_eq!(document["sync"]["contract"], "team-server-http");
        // Without a composed claim provider the manifest says so
        // instead of advertising a reservation capability this
        // process does not have.
        assert_eq!(document["claims"]["provider"], Value::Null);
        assert_eq!(document["claims"]["singleWriter"], false);
        assert_eq!(document["claims"]["fencing"], "unavailable");
    }

    #[test]
    fn document_reflects_the_composed_claims_provider() {
        let document = discovery_document(true, Vec::new(), false, Some("hosted-sql"));
        assert_eq!(document["claims"]["provider"], "hosted-sql");
        assert_eq!(document["claims"]["singleWriter"], true);
        assert_eq!(document["claims"]["fencing"], "writer-lease-generation");
    }

    #[test]
    fn bearer_token_parsing_requires_the_bearer_shape() {
        let mut headers = HeaderMap::new();
        assert_eq!(bearer_token(&headers), None);
        headers.insert(
            header::AUTHORIZATION,
            "Bearer tok-1".parse().expect("header"),
        );
        assert_eq!(bearer_token(&headers), Some("tok-1".to_string()));
        headers.insert(
            header::AUTHORIZATION,
            "Basic tok-1".parse().expect("header"),
        );
        assert_eq!(bearer_token(&headers), None);
        headers.insert(header::AUTHORIZATION, "Bearer ".parse().expect("header"));
        assert_eq!(bearer_token(&headers), None);
    }
}
