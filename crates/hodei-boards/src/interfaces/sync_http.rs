//! Native Boards HTTP sync profile (server side).
//!
//! Two routes over the durable hosted journal in PostgreSQL:
//!
//! - `GET /sources/{account}/{source}/sync-page?ref=&after=&limit=`
//!   serves one sequenced page strictly after the caller's numeric
//!   cursor. The page and its retained-window bound come from one
//!   snapshot query, so a reader never sees a hole where an
//!   in-flight publication will land.
//! - `POST /sources/{account}/{source}/sync-push` confirms one
//!   idempotent batch: the operation confirmation and its journal
//!   events commit in a single transaction, and the response is
//!   the stored receipt. Repeating the same key with the same
//!   body after a lost response returns the original receipt and
//!   publishes nothing twice; the same key with a different body
//!   is refused with 409 and publishes nothing.
//!
//! Authorization is the hosted scope layer (ReadSource for the
//! page, WriteSource for the push) plus a per-handler scope check
//! identical to the other hosted source routes. The router serves
//! exactly one trusted space, named by its constructor, mirroring
//! the team server composition; a path naming another space is
//! answered 404 without revealing it.
//!
//! This module only compiles with the `hosted-postgres` feature,
//! like the PostgreSQL journal it serves.

use std::sync::Arc;

use axum::extract::{Extension, Path, Query, State};
use axum::http::StatusCode;
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use hodei_authz::{Authorizer, PrincipalAuthenticator, VerifiedContext};
use hodei_authz_axum::authorize_with_state;
use hodei_boards_core::{RemoteEvent, SourceRevision};
use hodei_boards_store::{
    payload_hash, ConfirmOperation, HostedJournalEventInput, HostedJournalEventKind, OpStoreError,
    OperationState, OperationStore, PgOperationStore, PrepareOperation, SourceProfile,
};
use hodei_hrn::Hrn;
use serde_json::{json, Value};
use std::collections::HashMap;

use crate::authz::scope_authorize_state;
use crate::federation::now_unix;
use crate::hosted::{HostedAuthorizer, TrustedScope};

/// Lease lifetime (seconds) granted to a push writer. The lease
/// only fences the confirmation inside its own request; expiry
/// bounds how long a crashed push can block succession.
const PUSH_LEASE_TTL_SECONDS: i64 = 3_600;

/// Dependencies of the sync HTTP router.
#[derive(Clone)]
pub struct SyncHttpState {
    authenticator: Arc<dyn PrincipalAuthenticator>,
    authorizer: Arc<HostedAuthorizer>,
    store: Arc<PgOperationStore>,
    project_hrn: Option<Hrn>,
    source_hrn: Hrn,
}

impl SyncHttpState {
    /// Builds state for the one served space over the PostgreSQL
    /// operation store and the shared evaluator.
    #[must_use]
    pub fn new(
        authenticator: Arc<dyn PrincipalAuthenticator>,
        authorizer: Arc<HostedAuthorizer>,
        store: Arc<PgOperationStore>,
        project_hrn: Option<Hrn>,
        source_hrn: Hrn,
    ) -> Self {
        Self {
            authenticator,
            authorizer,
            store,
            project_hrn,
            source_hrn,
        }
    }
}

/// Builds the sync router: page and push routes behind the same
/// scope authorization layer as the hosted source routes.
pub fn router(state: SyncHttpState) -> Router {
    let scope_layer = from_fn_with_state(
        scope_authorize_state(
            state.authenticator.clone(),
            state.authorizer.clone() as Arc<dyn Authorizer>,
        ),
        authorize_with_state,
    );
    Router::new()
        .route(
            "/sources/{account}/{source}/sync-page",
            get(sync_page_handler),
        )
        .route(
            "/sources/{account}/{source}/sync-push",
            post(sync_push_handler),
        )
        .route_layer(scope_layer)
        .with_state(state)
}

fn json_response(status: StatusCode, value: Value) -> Response {
    (
        status,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        value.to_string(),
    )
        .into_response()
}

fn error_response(status: StatusCode, code: &str) -> Response {
    json_response(status, json!({ "error": code }))
}

/// Resolves the trusted scope only when the path names the served
/// space; anything else is the same 404 every foreign route gets.
fn served_scope(
    state: &SyncHttpState,
    account: &str,
    source: &str,
) -> Result<TrustedScope, Response> {
    if account != state.source_hrn.account() || source != state.source_hrn.resource_path() {
        return Err(error_response(StatusCode::NOT_FOUND, "not-found"));
    }
    TrustedScope::new(account, state.project_hrn.clone(), state.source_hrn.clone())
        .map_err(|_| error_response(StatusCode::NOT_FOUND, "not-found"))
}

fn store_error_response(error: &OpStoreError) -> Response {
    match error {
        OpStoreError::InvalidInput(_) => error_response(StatusCode::BAD_REQUEST, "invalid-input"),
        OpStoreError::JournalCursorExpired { earliest_available } => json_response(
            StatusCode::CONFLICT,
            json!({
                "error": "journal-cursor-expired",
                "earliestAvailable": earliest_available,
            }),
        ),
        OpStoreError::PayloadMismatch { .. }
        | OpStoreError::StaleGeneration { .. }
        | OpStoreError::StaleRef { .. }
        | OpStoreError::InvalidTransition { .. }
        | OpStoreError::LeaseContended { .. }
        | OpStoreError::UnresolvedEffects { .. }
        | OpStoreError::NoWriter { .. } => error_response(StatusCode::CONFLICT, "sync-conflict"),
        _ => error_response(StatusCode::INTERNAL_SERVER_ERROR, "storage-unavailable"),
    }
}

async fn sync_page_handler(
    State(state): State<SyncHttpState>,
    Extension(context): Extension<VerifiedContext>,
    Path((account, source)): Path<(String, String)>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    let scope = match served_scope(&state, &account, &source) {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    if !state.authorizer.can_read_source(&context, &scope) {
        return error_response(StatusCode::FORBIDDEN, "forbidden");
    }
    let Some(ref_name) = params.get("ref") else {
        return error_response(StatusCode::BAD_REQUEST, "invalid-input");
    };
    // An unparseable cursor is a client error, never a silent
    // restart from zero (which would replay the whole journal).
    let after: u64 = match params.get("after") {
        None => 0,
        Some(raw) => match raw.parse() {
            Ok(value) => value,
            Err(_) => return error_response(StatusCode::BAD_REQUEST, "invalid-input"),
        },
    };
    let limit: usize = match params.get("limit") {
        None => 500,
        Some(raw) => match raw.parse() {
            Ok(value) => value,
            Err(_) => return error_response(StatusCode::BAD_REQUEST, "invalid-input"),
        },
    };
    if limit == 0 {
        return error_response(StatusCode::BAD_REQUEST, "invalid-input");
    }
    let page = match state
        .store
        .hosted_journal_page_after(&state.source_hrn.canonical(), ref_name, after, limit)
        .await
    {
        Ok(page) => page,
        Err(error) => return store_error_response(&error),
    };
    let head = page.events.last().map_or(after, |event| event.sequence());
    debug_assert!(
        SourceRevision::provider_generation("hodei-boards", format!("seq-{head}")).is_ok()
    );
    let revision_value = json!({
        "kind": "provider-generation",
        "provider": "hodei-boards",
        "value": format!("seq-{head}"),
    });
    // A page filled to the limit may have more behind it; only a
    // short page certifies that the download reached the head.
    let complete = page.events.len() < limit;
    json_response(
        StatusCode::OK,
        json!({
            "refName": ref_name,
            "afterSequence": after,
            "earliestAvailable": page.earliest_available,
            "complete": complete,
            "observedAtUnix": now_unix(),
            "revision": revision_value,
            "events": page.events.iter().map(|event| match event.kind() {
                hodei_boards_core::RemoteEventKind::Upsert { content } => json!({
                    "sequence": event.sequence(),
                    "itemId": event.item_id(),
                    "kind": "upsert",
                    "content": content,
                }),
                hodei_boards_core::RemoteEventKind::Tombstone => json!({
                    "sequence": event.sequence(),
                    "itemId": event.item_id(),
                    "kind": "tombstone",
                }),
            }).collect::<Vec<_>>(),
        }),
    )
}

struct PushRequest {
    ref_name: String,
    idempotency_key: String,
    writer_id: String,
    confirmed_commit: String,
    events: Vec<HostedJournalEventInput>,
    /// Canonical payload bytes binding key, writer, commit and
    /// events: the stored payload hash is what makes a retry
    /// with a different body a conflict instead of a replay.
    payload: Vec<u8>,
}

fn parse_push_request(value: &Value) -> Result<PushRequest, Response> {
    let bad = || error_response(StatusCode::BAD_REQUEST, "invalid-input");
    let string_field = |name: &str| {
        value
            .get(name)
            .and_then(Value::as_str)
            .filter(|field| !field.is_empty())
            .map(str::to_string)
            .ok_or_else(bad)
    };
    let ref_name = string_field("refName")?;
    let idempotency_key = string_field("idempotencyKey")?;
    let writer_id = string_field("writerId")?;
    let confirmed_commit = string_field("confirmedCommit")?;
    let raw_events = value
        .get("events")
        .and_then(Value::as_array)
        .ok_or_else(bad)?;
    if raw_events.is_empty() {
        return Err(bad());
    }
    let mut events = Vec::with_capacity(raw_events.len());
    for entry in raw_events {
        let item_id = entry
            .get("itemId")
            .and_then(Value::as_str)
            .ok_or_else(bad)?;
        let input = match entry.get("kind").and_then(Value::as_str) {
            Some("upsert") => {
                let content = entry
                    .get("content")
                    .and_then(Value::as_str)
                    .ok_or_else(bad)?;
                // Core bounds are the journal bounds: validate
                // through the same constructor a fetched page
                // uses, before anything is prepared.
                RemoteEvent::upsert(1, item_id, content).map_err(|_| bad())?;
                HostedJournalEventInput {
                    item_id: item_id.to_string(),
                    kind: HostedJournalEventKind::Upsert {
                        content: content.to_string(),
                    },
                }
            }
            Some("tombstone") => {
                RemoteEvent::tombstone(1, item_id).map_err(|_| bad())?;
                HostedJournalEventInput {
                    item_id: item_id.to_string(),
                    kind: HostedJournalEventKind::Tombstone,
                }
            }
            _ => return Err(bad()),
        };
        events.push(input);
    }
    let payload = json!({
        "refName": ref_name,
        "idempotencyKey": idempotency_key,
        "writerId": writer_id,
        "confirmedCommit": confirmed_commit,
        "events": raw_events,
    })
    .to_string()
    .into_bytes();
    Ok(PushRequest {
        ref_name,
        idempotency_key,
        writer_id,
        confirmed_commit,
        events,
        payload,
    })
}

fn receipt_json(request: &PushRequest, generation: i64, sequences: &[u64]) -> Value {
    json!({
        "idempotencyKey": request.idempotency_key,
        "writerId": request.writer_id,
        "generation": generation,
        "confirmedCommit": request.confirmed_commit,
        "confirmedRefValue": request.ref_name,
        "sequences": sequences,
        "state": "confirmed",
    })
}

async fn sync_push_handler(
    State(state): State<SyncHttpState>,
    Extension(context): Extension<VerifiedContext>,
    Path((account, source)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    let scope = match served_scope(&state, &account, &source) {
        Ok(scope) => scope,
        Err(response) => return response,
    };
    if !state.authorizer.can_write_source(&context, &scope) {
        return error_response(StatusCode::FORBIDDEN, "forbidden");
    }
    let value: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return error_response(StatusCode::BAD_REQUEST, "invalid-input"),
    };
    let request = match parse_push_request(&value) {
        Ok(request) => request,
        Err(response) => return response,
    };
    let store = &state.store;
    let source_key = state.source_hrn.canonical();
    let expected_hash = payload_hash(&request.payload);

    // Replay first: a retry after a lost response recovers the
    // stored receipt without touching leases or the journal.
    match store.get(&request.idempotency_key).await {
        Ok(Some(existing)) => {
            let same = existing.source_key == source_key
                && existing.ref_name == request.ref_name
                && existing.writer_id == request.writer_id
                && existing.payload_hash == expected_hash;
            if !same {
                return error_response(StatusCode::CONFLICT, "sync-conflict");
            }
            return match existing.state {
                OperationState::Confirmed => json_response(
                    StatusCode::OK,
                    receipt_json(&request, existing.generation, &[]),
                ),
                OperationState::Prepared => {
                    confirm_push(
                        &state,
                        &request,
                        existing.generation,
                        existing.expected_old_ref_value.clone(),
                    )
                    .await
                }
                _ => error_response(StatusCode::CONFLICT, "sync-conflict"),
            };
        }
        Ok(None) => {}
        Err(error) => return store_error_response(&error),
    }

    // Fresh batch: take (or keep) the writer lease, prepare the
    // operation under it, then confirm operation and journal
    // events in the single transaction the store provides.
    let now = now_unix();
    let current = match store.current_writer(&source_key, &request.ref_name).await {
        Ok(current) => current,
        Err(error) => return store_error_response(&error),
    };
    let lease = match store
        .acquire_writer(
            &source_key,
            &request.ref_name,
            &request.writer_id,
            current,
            now + PUSH_LEASE_TTL_SECONDS,
        )
        .await
    {
        Ok(lease) => lease,
        Err(error) => return store_error_response(&error),
    };
    // The CAS base is the currently confirmed head ref value
    // (`None` before the first confirmation): preparing and
    // confirming against the same snapshot makes a concurrent
    // intervening confirmation fail typed instead of overwriting.
    let expected_old = match store.confirmed_head(&source_key, &request.ref_name).await {
        Ok(head) => head,
        Err(error) => return store_error_response(&error),
    };
    if let Err(error) = store
        .prepare_and_enqueue_audit(
            PrepareOperation {
                idempotency_key: request.idempotency_key.clone(),
                source_key: source_key.clone(),
                ref_name: request.ref_name.clone(),
                payload: request.payload.clone(),
                profile: SourceProfile::ServiceManaged,
                expected_old_ref_value: expected_old.clone(),
                writer_id: request.writer_id.clone(),
                generation: lease.generation,
            },
            None,
        )
        .await
    {
        return store_error_response(&error);
    }
    confirm_push(&state, &request, lease.generation, expected_old).await
}

async fn confirm_push(
    state: &SyncHttpState,
    request: &PushRequest,
    generation: i64,
    expected_old_ref_value: Option<String>,
) -> Response {
    match state
        .store
        .confirm_with_hosted_journal_events(
            ConfirmOperation {
                idempotency_key: request.idempotency_key.clone(),
                writer_id: request.writer_id.clone(),
                generation,
                confirmed_commit: request.confirmed_commit.clone(),
                confirmed_ref_value: request.ref_name.clone(),
                expected_old_ref_value,
            },
            None,
            &request.events,
        )
        .await
    {
        Ok((record, sequences)) if record.state == OperationState::Confirmed => json_response(
            StatusCode::OK,
            receipt_json(request, record.generation, &sequences),
        ),
        Ok(_) => error_response(StatusCode::CONFLICT, "sync-conflict"),
        Err(error) => store_error_response(&error),
    }
}
