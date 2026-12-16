//! Hosted HTTP entry point over Axum and the published authorization middleware.
//!
//! Routes are protected by `hodei_authz_axum::authorize_with_state`, which
//! authenticates the bearer credential through `PrincipalAuthenticator`,
//! evaluates Cedar through `Authorizer` and injects the resulting
//! [`VerifiedContext`] as a request extension. Handlers only read identity and
//! tenant from that extension; headers such as `x-tenant-id` are never read.
//! Registry use cases additionally compare the resource HRN account with the
//! verified account and map both cross-account and absent resources to 404.

use std::sync::Arc;

use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use hodei_authz::{Authorizer, PrincipalAuthenticator, VerifiedContext};
use hodei_authz_axum::authorize_with_state;
use hodei_boards_core::{
    WorkItemRef, HRN_BACKLOG_SOURCE_TYPE, HRN_PROJECT_TYPE, HRN_SERVICE,
};
use hodei_hrn::Hrn;

use crate::authz::{
    authorize_state, scope_authorize_state, DEFAULT_PARTITION, DEFAULT_REGION,
};
use crate::registry::{RegistryService, ScopeError};

/// Dependencies of the hosted HTTP router.
#[derive(Clone)]
pub struct HttpState {
    authenticator: Arc<dyn PrincipalAuthenticator>,
    authorizer: Arc<dyn Authorizer>,
    registry: Arc<RegistryService>,
}

impl HttpState {
    /// Builds HTTP state from the authenticator port, policy evaluator and
    /// registry use cases.
    #[must_use]
    pub fn new(
        authenticator: Arc<dyn PrincipalAuthenticator>,
        authorizer: Arc<dyn Authorizer>,
        registry: Arc<RegistryService>,
    ) -> Self {
        Self {
            authenticator,
            authorizer,
            registry,
        }
    }
}

/// Builds the hosted HTTP router exposing one scope entry per resource kind.
#[must_use]
pub fn router(state: HttpState) -> Router {
    let work_item_layer = from_fn_with_state(
        authorize_state(state.authenticator.clone(), state.authorizer.clone()),
        authorize_with_state,
    );
    let scope_layer = from_fn_with_state(
        scope_authorize_state(state.authenticator.clone(), state.authorizer.clone()),
        authorize_with_state,
    );

    let work_items = Router::new()
        .route("/work-items/{account}/{*path}", get(work_item_handler))
        .route_layer(work_item_layer);
    let scopes = Router::new()
        .route("/projects/{account}/{*path}", get(project_handler))
        .route("/sources/{account}/{*path}", get(source_handler))
        .route_layer(scope_layer);
    work_items.merge(scopes).with_state(state)
}

async fn work_item_handler(
    State(state): State<HttpState>,
    Extension(context): Extension<VerifiedContext>,
    Path((account, path)): Path<(String, String)>,
) -> Response {
    let path = path.trim_start_matches('/');
    let item = match WorkItemRef::new(DEFAULT_PARTITION, DEFAULT_REGION, &account, path) {
        Ok(item) => item,
        Err(_) => return (StatusCode::BAD_REQUEST, "bad request").into_response(),
    };
    match state.registry.resolve_work_item(&context, &item) {
        Ok(resolved) => (StatusCode::OK, resolved.to_string()).into_response(),
        Err(error) => scope_error_response(error),
    }
}

async fn project_handler(
    State(state): State<HttpState>,
    Extension(context): Extension<VerifiedContext>,
    Path((account, path)): Path<(String, String)>,
) -> Response {
    let path = path.trim_start_matches('/');
    let project_hrn = match Hrn::new(
        DEFAULT_PARTITION,
        HRN_SERVICE,
        DEFAULT_REGION,
        &account,
        HRN_PROJECT_TYPE,
        path,
    ) {
        Ok(hrn) => hrn,
        Err(_) => return (StatusCode::BAD_REQUEST, "bad request").into_response(),
    };
    match state.registry.select_project(&context, &project_hrn) {
        Ok(selection) => {
            let body = format!(
                "project={}\nsource={}\nrepositories={}\nviews={}\n",
                selection.project().hrn(),
                selection.source().source_id(),
                selection.repositories().len(),
                selection.views().len()
            );
            (StatusCode::OK, body).into_response()
        }
        Err(error) => scope_error_response(error),
    }
}

async fn source_handler(
    State(state): State<HttpState>,
    Extension(context): Extension<VerifiedContext>,
    Path((account, path)): Path<(String, String)>,
) -> Response {
    let path = path.trim_start_matches('/');
    let source_hrn = match Hrn::new(
        DEFAULT_PARTITION,
        HRN_SERVICE,
        DEFAULT_REGION,
        &account,
        HRN_BACKLOG_SOURCE_TYPE,
        path,
    ) {
        Ok(hrn) => hrn,
        Err(_) => return (StatusCode::BAD_REQUEST, "bad request").into_response(),
    };
    match state.registry.select_source_hrn(&context, &source_hrn) {
        Ok(source) => {
            let body = format!(
                "source={}\nlocation={}\nauthority={}\ncanRead={}\ncanWrite={}\n",
                source.source_id(),
                source.canonical_location(),
                source.authority_mode(),
                source.capabilities().can_read(),
                source.capabilities().can_write()
            );
            (StatusCode::OK, body).into_response()
        }
        Err(error) => scope_error_response(error),
    }
}

fn scope_error_response(error: ScopeError) -> Response {
    match error {
        ScopeError::NotFound => (StatusCode::NOT_FOUND, "not found").into_response(),
        ScopeError::InvalidInput(_) => (StatusCode::BAD_REQUEST, "bad request").into_response(),
        ScopeError::Conflict(_) => (StatusCode::CONFLICT, "conflict").into_response(),
        ScopeError::NotEditable(_) => (StatusCode::FORBIDDEN, "forbidden").into_response(),
        ScopeError::Storage(_) => {
            (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
        }
    }
}
