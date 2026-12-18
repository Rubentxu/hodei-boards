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

use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use hodei_authz::{Authorizer, PrincipalAuthenticator, VerifiedContext};
use hodei_authz_axum::authorize_with_state;
use hodei_boards_core::{WorkItemRef, HRN_BACKLOG_SOURCE_TYPE, HRN_PROJECT_TYPE, HRN_SERVICE};
use hodei_hrn::Hrn;

use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::search::{SearchTypes, TaskFilterOptions};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

use crate::authz::{authorize_state, scope_authorize_state, DEFAULT_PARTITION, DEFAULT_REGION};
use crate::hosted::{HostedError, HostedQueryService, TrustedScope};
use crate::interfaces::local_api::snapshot_task_json;
use crate::registry::{RegistryService, ScopeError};

/// Dependencies of the hosted HTTP router.
#[derive(Clone)]
pub struct HttpState {
    authenticator: Arc<dyn PrincipalAuthenticator>,
    authorizer: Arc<dyn Authorizer>,
    registry: Arc<RegistryService>,
    hosted: Option<Arc<HostedQueryService>>,
    hosted_project: Option<ProjectContext>,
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
            hosted: None,
            hosted_project: None,
        }
    }

    /// Enables the HST-03 hosted query surfaces over `service`. The
    /// middleware authorizer is rebound to the service evaluator, so
    /// collection decisions and per-record use-case decisions share
    /// one effective bundle revision; publishing a new bundle revokes
    /// both together.
    #[must_use]
    pub fn with_hosted_service(mut self, service: Arc<HostedQueryService>) -> Self {
        self.authorizer = service.authorizer();
        self.hosted = Some(service);
        self
    }

    /// Binds the project context used to render hosted exports
    /// (configuration and milestones) for the trusted source.
    #[must_use]
    pub fn with_hosted_project(mut self, project: ProjectContext) -> Self {
        self.hosted_project = Some(project);
        self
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
    let mut scopes = Router::new().route("/projects/{account}/{*path}", get(project_handler));
    if state.hosted.is_some() {
        // The wildcard source route conflicts with the collection
        // routes below in the axum router; the plain source entry is
        // the single-segment route instead (a sourceId has no '/').
        scopes = scopes
            .route("/sources/{account}/{source}", get(source_handler))
            .route("/sources/{account}/{source}/tasks", get(hosted_list_tasks))
            .route("/sources/{account}/{source}/search", get(hosted_search))
            .route("/sources/{account}/{source}/export", get(hosted_export))
            .route("/sources/{account}/{source}/events", get(hosted_events))
            .route(
                "/sources/{account}/{source}/diagnostics",
                get(hosted_diagnostics),
            );
    } else {
        scopes = scopes.route("/sources/{account}/{*path}", get(source_handler));
    }
    let scopes = scopes.route_layer(scope_layer);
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
    if let Some(service) = &state.hosted {
        return hosted_work_item_response(service, &context, &item);
    }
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

fn hosted_error_response(error: HostedError) -> Response {
    match error {
        HostedError::NotFound => (StatusCode::NOT_FOUND, "not found").into_response(),
        HostedError::InvalidCursor | HostedError::InvalidAction => {
            (StatusCode::BAD_REQUEST, "bad request").into_response()
        }
        HostedError::StaleRevision => (StatusCode::CONFLICT, "stale revision").into_response(),
        HostedError::InvalidBundle | HostedError::Storage => {
            (StatusCode::INTERNAL_SERVER_ERROR, "internal error").into_response()
        }
    }
}

fn source_hrn(account: &str, source: &str) -> Result<Hrn, Response> {
    Hrn::new(
        DEFAULT_PARTITION,
        HRN_SERVICE,
        DEFAULT_REGION,
        account,
        HRN_BACKLOG_SOURCE_TYPE,
        source,
    )
    .map_err(|_| (StatusCode::BAD_REQUEST, "bad request").into_response())
}

fn resolve_scope(
    service: &HostedQueryService,
    context: &VerifiedContext,
    account: &str,
    source: &str,
) -> Result<TrustedScope, Response> {
    let hrn = source_hrn(account, source)?;
    service
        .scope_for_source(context, &hrn)
        .map_err(hosted_error_response)
}

fn json_response(status: StatusCode, value: Value) -> Response {
    (
        status,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        value.to_string(),
    )
        .into_response()
}

/// Scrubs serialized task references to withheld records, mirroring
/// the hosted export rule for single-task views.
fn scrub_task_references(value: &mut Value, visible_ids: &[String], prefix: &str) {
    let Value::Object(map) = value else {
        return;
    };
    if let Some(Value::Array(deps)) = map.get_mut("dependencies") {
        deps.retain(|dep| {
            dep.as_str().is_some_and(|id| {
                visible_ids
                    .iter()
                    .any(|v| hodei_boards_backlog::task::task_ids_equal(id, v, prefix))
            })
        });
    }
    if let Some(Value::String(parent)) = map.get("parentTaskId").cloned() {
        let visible = visible_ids
            .iter()
            .any(|v| hodei_boards_backlog::task::task_ids_equal(&parent, v, prefix));
        if !visible {
            map.insert("parentTaskId".to_string(), Value::Null);
        }
    }
}

async fn hosted_list_tasks(
    State(state): State<HttpState>,
    Extension(context): Extension<VerifiedContext>,
    Path((account, source)): Path<(String, String)>,
) -> Response {
    let Some(service) = &state.hosted else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let scope = match resolve_scope(service, &context, &account, &source) {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    match service.list_tasks(&context, &scope) {
        Ok(tasks) => {
            let prefix = "task";
            let visible_ids: Vec<String> = tasks.iter().map(|(task, _)| task.id.clone()).collect();
            let body: Vec<Value> = tasks
                .iter()
                .map(|(task, readiness)| {
                    let mut value = snapshot_task_json(task);
                    scrub_task_references(&mut value, &visible_ids, prefix);
                    if let Value::Object(map) = &mut value {
                        map.insert("isReady".to_string(), json!(readiness.is_ready));
                        map.insert("isBlocked".to_string(), json!(readiness.is_blocked));
                        map.insert(
                            "hiddenOrMissingDependencies".to_string(),
                            json!(readiness.hidden_or_missing_count),
                        );
                        map.insert(
                            "readinessExplanation".to_string(),
                            json!(readiness.explanation),
                        );
                    }
                    value
                })
                .collect();
            json_response(StatusCode::OK, Value::Array(body))
        }
        Err(error) => hosted_error_response(error),
    }
}

fn hosted_work_item_response(
    service: &HostedQueryService,
    context: &VerifiedContext,
    item: &WorkItemRef,
) -> Response {
    let sources = match service.scope_for_source_list(context) {
        Ok(sources) => sources,
        Err(error) => return hosted_error_response(error),
    };
    for scope in &sources {
        if let Ok(task) = service.get_task(context, scope, item.path()) {
            let visible = service
                .list_tasks(context, scope)
                .unwrap_or_default()
                .into_iter()
                .map(|(visible_task, _)| visible_task.id.clone())
                .collect::<Vec<_>>();
            let mut value = snapshot_task_json(&task);
            scrub_task_references(&mut value, &visible, "task");
            let readiness = service
                .list_tasks(context, scope)
                .unwrap_or_default()
                .into_iter()
                .find(|(visible_task, _)| visible_task.id == task.id)
                .map(|(_, readiness)| readiness);
            if let Value::Object(map) = &mut value {
                if let Some(readiness) = readiness {
                    map.insert("isReady".to_string(), json!(readiness.is_ready));
                    map.insert("isBlocked".to_string(), json!(readiness.is_blocked));
                    map.insert(
                        "readinessExplanation".to_string(),
                        json!(readiness.explanation),
                    );
                }
            }
            return json_response(StatusCode::OK, value);
        }
    }
    (StatusCode::NOT_FOUND, "not found").into_response()
}

async fn hosted_search(
    State(state): State<HttpState>,
    Extension(context): Extension<VerifiedContext>,
    Path((account, source)): Path<(String, String)>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(service) = &state.hosted else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let scope = match resolve_scope(service, &context, &account, &source) {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    let query = params
        .get("q")
        .or_else(|| params.get("query"))
        .map(String::as_str)
        .unwrap_or("");
    let mut types = SearchTypes::default();
    if let Some(raw_types) = params.get("types").or_else(|| params.get("type")) {
        types = SearchTypes {
            task: false,
            document: false,
            decision: false,
        };
        for part in raw_types.split(',').map(str::trim) {
            match part.to_ascii_lowercase().as_str() {
                "task" => types.task = true,
                "document" => types.document = true,
                "decision" => types.decision = true,
                _ => {}
            }
        }
        if types.is_empty() {
            types = SearchTypes::default();
        }
    }
    let limit = params
        .get("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|value| *value > 0);
    match service.search(
        &context,
        &scope,
        query,
        types,
        &TaskFilterOptions::default(),
        limit,
    ) {
        Ok(hits) => {
            let body: Vec<Value> = hits
                .iter()
                .map(|hit| {
                    json!({
                        "kind": hit.kind,
                        "id": hit.id,
                        "title": hit.title,
                        "score": hit.score,
                        "matches": hit.matches.iter().map(|m| json!({
                            "key": m.key,
                            "value": m.value,
                            "indices": m.indices,
                        })).collect::<Vec<_>>(),
                    })
                })
                .collect();
            json_response(StatusCode::OK, Value::Array(body))
        }
        Err(error) => hosted_error_response(error),
    }
}

async fn hosted_export(
    State(state): State<HttpState>,
    Extension(context): Extension<VerifiedContext>,
    Path((account, source)): Path<(String, String)>,
) -> Response {
    let Some(service) = &state.hosted else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let scope = match resolve_scope(service, &context, &account, &source) {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    let Some(project) = &state.hosted_project else {
        return hosted_error_response(HostedError::Storage);
    };
    let corpus = match service.load_for_export(&scope) {
        Ok(corpus) => corpus,
        Err(error) => return hosted_error_response(error),
    };
    let export = service.export(&context, &scope, project, &corpus);
    json_response(StatusCode::OK, export.snapshot)
}

async fn hosted_diagnostics(
    State(state): State<HttpState>,
    Extension(context): Extension<VerifiedContext>,
    Path((account, source)): Path<(String, String)>,
) -> Response {
    let Some(service) = &state.hosted else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    if let Err(response) = resolve_scope(service, &context, &account, &source) {
        return response;
    }
    json_response(StatusCode::OK, service.diagnostic().to_json())
}

struct EventStreamState {
    service: Arc<HostedQueryService>,
    context: VerifiedContext,
    scope: TrustedScope,
    subscription: crate::hosted::HostedSubscription,
    cursor: Option<String>,
    started: bool,
}

async fn hosted_events(
    State(state): State<HttpState>,
    Extension(context): Extension<VerifiedContext>,
    Path((account, source)): Path<(String, String)>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let Some(service) = &state.hosted else {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    };
    let scope = match resolve_scope(service, &context, &account, &source) {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    let cursor = params.get("cursor").cloned();
    if params.get("stream").is_some_and(|v| v == "1") {
        let subscription = service.subscribe(&context, &scope);
        if !subscription.allows(service.authorizer().as_ref(), &context, &scope) {
            return (StatusCode::FORBIDDEN, "forbidden").into_response();
        }
        let stream_state = EventStreamState {
            service: Arc::clone(service),
            context: context.clone(),
            scope: scope.clone(),
            subscription,
            cursor,
            started: false,
        };
        let stream = futures_util::stream::unfold(stream_state, |mut stream_state| async move {
            if !stream_state.started {
                stream_state.started = true;
                let event = axum::response::sse::Event::default()
                    .event("connected")
                    .data(
                        json!({"bundleRevision": stream_state.service.diagnostic().revision})
                            .to_string(),
                    );
                return Some((Ok::<_, std::convert::Infallible>(event), stream_state));
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
            let authorizer = stream_state.service.authorizer();
            if !stream_state.subscription.allows(
                authorizer.as_ref(),
                &stream_state.context,
                &stream_state.scope,
            ) {
                return None;
            }
            match stream_state.service.replay(
                &stream_state.context,
                &stream_state.scope,
                stream_state.cursor.as_deref(),
            ) {
                Ok((events, next_cursor)) => {
                    stream_state.cursor = Some(next_cursor);
                    if events.is_empty() {
                        let event = axum::response::sse::Event::default().comment("poll");
                        Some((Ok(event), stream_state))
                    } else {
                        let data = json!({
                            "events": events.iter().map(|e| json!({
                                "seq": e.seq,
                                "kind": e.kind,
                                "taskId": e.task_id,
                            })).collect::<Vec<_>>(),
                        })
                        .to_string();
                        let event = axum::response::sse::Event::default()
                            .event("events")
                            .data(data);
                        Some((Ok(event), stream_state))
                    }
                }
                Err(_) => None,
            }
        });
        let mut response = axum::response::Sse::new(stream).into_response();
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            "no-cache".parse().expect("header"),
        );
        return response;
    }
    match service.replay(&context, &scope, cursor.as_deref()) {
        Ok((events, next_cursor)) => json_response(
            StatusCode::OK,
            json!({
                "bundleRevision": service.diagnostic().revision,
                "nextCursor": next_cursor,
                "events": events.iter().map(|e| json!({
                    "seq": e.seq,
                    "kind": e.kind,
                    "taskId": e.task_id,
                })).collect::<Vec<_>>(),
            }),
        ),
        Err(error) => hosted_error_response(error),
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
