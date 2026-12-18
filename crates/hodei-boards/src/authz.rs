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
use hodei_boards_core::{WorkItemRef, HRN_BACKLOG_SOURCE_TYPE, HRN_PROJECT_TYPE, HRN_SERVICE};
use hodei_hrn::Hrn;

/// Action allowing reading a work item.
pub const ACTION_READ: &str = "ReadWorkItem";

/// Action allowing mutating a work item.
pub const ACTION_WRITE: &str = "WriteWorkItem";

/// Action allowing reading a project.
pub const ACTION_READ_PROJECT: &str = "ReadProject";

/// Action allowing mutating a project.
pub const ACTION_WRITE_PROJECT: &str = "WriteProject";

/// Action allowing reading a backlog source.
pub const ACTION_READ_SOURCE: &str = "ReadSource";

/// Action allowing mutating a backlog source.
pub const ACTION_WRITE_SOURCE: &str = "WriteSource";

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

/// Builds the Axum middleware state wired with the Boards scope resolver.
#[must_use]
pub fn scope_authorize_state(
    authenticator: Arc<dyn PrincipalAuthenticator>,
    authorizer: Arc<dyn Authorizer>,
) -> AuthorizeState {
    AuthorizeState::new(authenticator, authorizer, Arc::new(ScopeTarget))
}

/// Route-to-policy target resolver for project and source scope routes.
///
/// Path shapes: `/projects/{account}/{*path}` and
/// `/sources/{account}/{*path}`. The account is taken from the route path
/// and validated by the HRN contract; identity headers are never consulted.
/// The use case still compares the HRN account with the verified principal
/// account, so this resolver is not the cross-account boundary.
#[derive(Debug, Default, Clone, Copy)]
pub struct ScopeTarget;

impl AuthorizationTarget for ScopeTarget {
    fn resolve(&self, request: &Request<Body>) -> Result<Target, TargetError> {
        let path = request.uri().path();
        let (rest, resource_type, read_action, write_action, first_segment_only) =
            if let Some(rest) = path.strip_prefix("/projects/") {
                // Federation routes live below the project
                // (for example /projects/{account}/{project}/federation);
                // a project path has no '/', so the collection decision
                // is taken on the first segment and per-source decisions
                // happen in the federation use case.
                (
                    rest,
                    HRN_PROJECT_TYPE,
                    ACTION_READ_PROJECT,
                    ACTION_WRITE_PROJECT,
                    true,
                )
            } else if let Some(rest) = path.strip_prefix("/sources/") {
                // Hosted collection routes append `/tasks`, `/search`,
                // `/export`, `/events` below the source. A sourceId
                // cannot contain '/', so the collection decision is
                // taken on the source HRN (first segment) and per-record
                // decisions happen in the use case.
                (
                    rest,
                    HRN_BACKLOG_SOURCE_TYPE,
                    ACTION_READ_SOURCE,
                    ACTION_WRITE_SOURCE,
                    true,
                )
            } else {
                return Err(TargetError::BadRequest);
            };
        let (account, resource_path) = rest.split_once('/').ok_or(TargetError::BadRequest)?;
        let resource_path = if first_segment_only {
            resource_path.split('/').next().unwrap_or(resource_path)
        } else {
            resource_path
        };
        if account.is_empty() || resource_path.is_empty() {
            return Err(TargetError::BadRequest);
        }
        let hrn = Hrn::new(
            DEFAULT_PARTITION,
            HRN_SERVICE,
            DEFAULT_REGION,
            account,
            resource_type,
            resource_path,
        )
        .map_err(|_| TargetError::BadRequest)?;
        let resource = ResourceRef::new(hrn).map_err(|_| TargetError::Internal)?;
        let action_name = match *request.method() {
            Method::GET | Method::HEAD => read_action,
            Method::POST | Method::PUT | Method::PATCH | Method::DELETE => write_action,
            _ => return Err(TargetError::UnsupportedMethod),
        };
        let action = ActionId::new("boards", action_name).map_err(|_| TargetError::Internal)?;
        Ok(Target::new(action, resource))
    }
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

    #[test]
    fn scope_target_maps_federation_routes_to_project_and_source_actions() {
        let read_federation = ScopeTarget
            .resolve(&request("GET", "/projects/acme/proj/federation"))
            .expect("read target");
        assert_eq!(
            read_federation.action,
            ActionId::new("boards", ACTION_READ_PROJECT).expect("action")
        );
        assert_eq!(
            read_federation.resource.hrn().canonical(),
            "hrn:hodei:boards:global:acme:Project/proj"
        );
        let rebuild = ScopeTarget
            .resolve(&request("POST", "/projects/acme/proj/federation/rebuild"))
            .expect("rebuild target");
        assert_eq!(
            rebuild.action,
            ActionId::new("boards", ACTION_WRITE_PROJECT).expect("action")
        );
        assert_eq!(
            rebuild.resource.hrn().canonical(),
            "hrn:hodei:boards:global:acme:Project/proj"
        );
        let edit = ScopeTarget
            .resolve(&request("PATCH", "/sources/acme/src-a/items/HDB-1"))
            .expect("edit target");
        assert_eq!(
            edit.action,
            ActionId::new("boards", ACTION_WRITE_SOURCE).expect("action")
        );
        assert_eq!(
            edit.resource.hrn().canonical(),
            "hrn:hodei:boards:global:acme:BacklogSource/src-a"
        );
    }
}
