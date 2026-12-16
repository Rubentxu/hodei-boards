//! Authorization composition for Boards over the published Hodei contracts.
//!
//! `hodei-authz` supplies the verified-principal model and policy evaluation;
//! `hodei-authz-axum` supplies the fail-closed Axum middleware. This module
//! only maps Boards HTTP routes to the `boards` service action and the
//! work-item HRN owned by `hodei-boards-core`.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Method, Request};
use hodei_authz::{ActionId, Authorizer, PrincipalAuthenticator, ResourceRef};
use hodei_authz_axum::{AuthorizationTarget, AuthorizeState, Target, TargetError};
use hodei_boards_core::WorkItemRef;

/// Action allowing reading a work item.
pub const ACTION_READ: &str = "ReadWorkItem";

/// Action allowing mutating a work item.
pub const ACTION_WRITE: &str = "WriteWorkItem";

/// Partition used for work-item HRNs created by the route target resolver.
pub const DEFAULT_PARTITION: &str = "hodei";

/// Region used for work-item HRNs created by the route target resolver.
pub const DEFAULT_REGION: &str = "global";

/// Route-to-policy target resolver for the Boards work-item surface.
///
/// Path shape: `/work-items/{account}/{*path}`. The account comes from the
/// route path and is validated by the HRN contract; identity headers are never
/// consulted.
#[derive(Debug, Default, Clone, Copy)]
pub struct WorkItemTarget;

impl AuthorizationTarget for WorkItemTarget {
    fn resolve(&self, request: &Request<Body>) -> Result<Target, TargetError> {
        let rest = request
            .uri()
            .path()
            .strip_prefix("/work-items/")
            .ok_or(TargetError::BadRequest)?;
        let (account, item_path) = rest.split_once('/').ok_or(TargetError::BadRequest)?;
        if account.is_empty() || item_path.is_empty() {
            return Err(TargetError::BadRequest);
        }

        let item = WorkItemRef::new(DEFAULT_PARTITION, DEFAULT_REGION, account, item_path)
            .map_err(|_| TargetError::BadRequest)?;
        let resource = ResourceRef::new(item.hrn().clone()).map_err(|_| TargetError::Internal)?;
        let action_name = match *request.method() {
            Method::GET | Method::HEAD => ACTION_READ,
            Method::POST | Method::PUT | Method::PATCH | Method::DELETE => ACTION_WRITE,
            _ => return Err(TargetError::UnsupportedMethod),
        };
        let action = ActionId::new("boards", action_name).map_err(|_| TargetError::Internal)?;
        Ok(Target::new(action, resource))
    }
}

/// Builds the Axum middleware state wired with the Boards target resolver.
///
/// The caller supplies the authenticator and authorizer adapters; this
/// function only fixes the Boards target resolution.
#[must_use]
pub fn authorize_state(
    authenticator: Arc<dyn PrincipalAuthenticator>,
    authorizer: Arc<dyn Authorizer>,
) -> AuthorizeState {
    AuthorizeState::new(authenticator, authorizer, Arc::new(WorkItemTarget))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str, uri: &str) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .expect("request")
    }

    #[test]
    fn get_maps_to_read_action_and_work_item_hrn() {
        let resolved = WorkItemTarget
            .resolve(&request("GET", "/work-items/acme/HDB-1"))
            .expect("target");
        assert_eq!(
            resolved.action,
            ActionId::new("boards", ACTION_READ).expect("action")
        );
        assert_eq!(resolved.resource.account().as_str(), "acme");
        assert_eq!(
            resolved.resource.hrn().canonical(),
            "hrn:hodei:boards:global:acme:WorkItem/HDB-1"
        );
    }

    #[test]
    fn write_methods_map_to_write_action_and_nested_paths_are_preserved() {
        let resolved = WorkItemTarget
            .resolve(&request("PATCH", "/work-items/acme/HDB-1/subtask"))
            .expect("target");
        assert_eq!(
            resolved.action,
            ActionId::new("boards", ACTION_WRITE).expect("action")
        );
        assert_eq!(resolved.resource.hrn().resource_path(), "HDB-1/subtask");
    }

    #[test]
    fn rejects_foreign_paths_invalid_accounts_and_methods() {
        assert!(WorkItemTarget
            .resolve(&request("GET", "/projects/acme/HDB-1"))
            .is_err());
        assert!(WorkItemTarget
            .resolve(&request("GET", "/work-items/-bad/HDB-1"))
            .is_err());
        assert!(WorkItemTarget
            .resolve(&request("TRACE", "/work-items/acme/HDB-1"))
            .is_err());
    }
}
