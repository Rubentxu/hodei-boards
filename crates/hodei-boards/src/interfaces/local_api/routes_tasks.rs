//! Thin HTTP handlers of the task-reading family (HDB-135).
//!
//! Request parsing and response representation live here; corpus
//! loading, visibility filtering, validation and selection live in
//! the `task_read` use cases. The host policy guard stays in the
//! parent module's router layer, ahead of every handler, exactly
//! as before the extraction, and the shared task JSON rendering
//! helpers stay with the other families until the response stage.

use axum::extract::{Extension, Path as AxPath, RawQuery, State};
use axum::http::StatusCode;
use axum::response::Response;
use hodei_authz::VerifiedContext;
use serde_json::Value;

use super::task_read::{
    read_archived_tasks, read_drafts, read_task_detail, read_task_list, TaskClaimSummary,
    TaskCollectionRead, TaskDetailRead, TaskListRead, TaskListRequest,
};
use super::{
    attach_task_readiness, collect_delimited_query, json_response, query_all, query_first,
    query_pairs, task_detail_json, task_json_with, task_json_with_override, TaskJsonOptions,
};

/// Decodes the `GET /api/tasks` query string preserving repeated
/// parameters, exactly as the pre-extraction handler did.
fn parse_task_list_request(raw_query: Option<&str>) -> TaskListRequest {
    let pairs = query_pairs(raw_query);
    let mut label_params = query_all(&pairs, "label");
    label_params.extend(query_all(&pairs, "labels"));
    if let Some(csv) = query_first(&pairs, "labels") {
        if !csv.is_empty() {
            label_params.extend(csv.split(',').map(str::to_string));
        }
    }
    let labels: Vec<String> = label_params
        .into_iter()
        .map(|label| label.trim().to_string())
        .filter(|label| !label.is_empty())
        .collect();
    TaskListRequest {
        status: query_first(&pairs, "status").filter(|value| !value.is_empty()),
        assignee: query_first(&pairs, "assignee").filter(|value| !value.is_empty()),
        parent: query_first(&pairs, "parent").filter(|value| !value.is_empty()),
        priority: query_first(&pairs, "priority").filter(|value| !value.is_empty()),
        cross_branch: query_first(&pairs, "crossBranch").as_deref() != Some("false"),
        exclude_params: collect_delimited_query(
            &pairs,
            &[
                "excludeStatus",
                "exclude-status",
                "excludeStatuses",
                "exclude-statuses",
            ],
        ),
        labels,
    }
}

/// Lists the tasks of the project.
pub(super) async fn list_tasks(
    State(state): State<super::LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    RawQuery(raw_query): RawQuery,
) -> Response {
    let request = parse_task_list_request(raw_query.as_deref());
    match read_task_list(&state, &context, &request) {
        Ok(read) => render_task_list(&state, read),
        Err(error) => error.into_response(),
    }
}

/// Renders one filtered list read: shared task JSON with the
/// service-read last-modified override, readiness attached over
/// the visible corpus, then hosted reference scrubbing.
fn render_task_list(state: &super::LocalApiState, read: TaskListRead) -> Response {
    let body: Vec<Value> = read
        .selected
        .iter()
        .map(|task| {
            let options = TaskJsonOptions {
                last_modified: false,
                source: read.source,
            };
            let mut value = task_json_with_override(
                task,
                options,
                read.metadata.get(&task.id).map(String::as_str),
            );
            attach_task_readiness(&mut value, task, &read.corpus, &read.config);
            if let Some(summary) = read.claims.get(&task.id) {
                attach_task_claim(&mut value, summary);
            }
            state.hosted_scrub_task_value(
                &mut value,
                &read.corpus,
                &read.visible_documents,
                &read.prefix,
            );
            value
        })
        .collect();
    json_response(StatusCode::OK, Value::Array(body))
}

/// Adds the claim dimension to one serialized list task (HDB-336),
/// under the same field names and null semantics as
/// `GET /api/tasks/{id}/eligibility`: `claimState` plus null-or-value
/// `claimHolderSubject`, `claimGeneration` and `leaseExpiresAtUnix`.
/// Additive only; consumers that ignore unknown keys are unaffected.
fn attach_task_claim(value: &mut Value, summary: &TaskClaimSummary) {
    if let Value::Object(map) = value {
        map.insert(
            "claimState".to_string(),
            Value::String(summary.claim_state.clone()),
        );
        map.insert(
            "claimHolderSubject".to_string(),
            match &summary.holder_subject {
                Some(holder) => Value::String(holder.clone()),
                None => Value::Null,
            },
        );
        map.insert(
            "claimGeneration".to_string(),
            summary
                .generation
                .map_or(Value::Null, |generation| generation.into()),
        );
        map.insert(
            "leaseExpiresAtUnix".to_string(),
            summary
                .lease_expires_at_unix
                .map_or(Value::Null, |lease| lease.into()),
        );
    }
}

/// Reads one task or draft.
pub(super) async fn get_task(
    State(state): State<super::LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    AxPath(id): AxPath<String>,
) -> Response {
    match read_task_detail(&state, &context, &id) {
        Ok(read) => render_task_detail(&state, read),
        Err(error) => error.into_response(),
    }
}

/// Renders one detail read with its dependency graph and the
/// branch-specific scrub corpus.
fn render_task_detail(state: &super::LocalApiState, read: TaskDetailRead) -> Response {
    let mut value = task_detail_json(
        &read.task,
        &read.corpus,
        &read.config,
        read.source,
        read.include_last_modified.as_deref(),
    );
    state.hosted_scrub_task_value(
        &mut value,
        &read.scrub_corpus,
        &read.visible_documents,
        &read.prefix,
    );
    json_response(StatusCode::OK, value)
}

/// Lists the archived tasks of the project.
pub(super) async fn list_archived_tasks(
    State(state): State<super::LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    let read = read_archived_tasks(&state, &context);
    render_task_collection(&state, &read, TaskJsonOptions::updated())
}

/// Lists the drafts of the project.
pub(super) async fn list_drafts(
    State(state): State<super::LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    let read = read_drafts(&state, &context);
    render_task_collection(&state, &read, TaskJsonOptions::draft())
}

/// Renders one plain collection read with the given task JSON
/// options and hosted reference scrubbing.
fn render_task_collection(
    state: &super::LocalApiState,
    read: &TaskCollectionRead,
    options: TaskJsonOptions,
) -> Response {
    let body: Vec<Value> = read
        .tasks
        .iter()
        .map(|task| {
            let mut value = task_json_with(task, options);
            state.hosted_scrub_task_value(
                &mut value,
                &read.corpus,
                &read.visible_documents,
                &read.prefix,
            );
            value
        })
        .collect();
    json_response(StatusCode::OK, Value::Array(body))
}
