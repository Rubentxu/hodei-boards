//! Wake feed over the local API (HDB-369 / R12-WAKE).
//!
//! Three read-only routes over the shared durable wake service
//! ([`crate::watch::poll_project`]), with the same cursor and
//! identity semantics as the `watch` CLI command:
//!
//! - `GET /api/wake?actor=<a>&cursor=<n>` — one fetch: a JSON
//!   document with the visible events after the cursor, the
//!   cursor to resume from and `coverageComplete`.
//! - `GET /api/wake/events?actor=<a>&cursor=<n>` — the same feed
//!   as server-sent events: one `data:` JSON document per wake
//!   event, a `coverage-gap` document (which then resumes at the
//!   retained window) when the cursor lagged behind it, and an
//!   `access-revoked` document before closing on revocation.
//! - `GET /api/wake/ws?actor=<a>&cursor=<n>` — the same stream
//!   over a WebSocket, one text frame per event.
//!
//! The actor is the declared local identity of the single-user
//! profile (the Host/Origin guard is the trust boundary); the
//! visible set is the local My Work scope recomputed per poll
//! and filtered before delivery, so an actor never receives
//! another task's payload. The hosted profile refuses these
//! routes: hosted delivery stays with its authorizer-gated
//! surfaces, and serving the local scope there would bypass it.
//! Streams poll the corpus per wake cycle and persist feed
//! state before handing events out, exactly like the CLI.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use axum::extract::{Query, State, WebSocketUpgrade};
use axum::http::{header, StatusCode};
use axum::response::sse::Event as SseEvent;
use axum::response::{IntoResponse, Response, Sse};
use serde_json::{json, Value};

use super::{error_response, json_response, LocalApiState};
use crate::watch::{poll_project, WakePoll, WakePollOutcome, MAX_WAKE_ACTOR_LEN};

/// Why a wake route refused before streaming anything.
enum WakeRejection {
    /// Missing or invalid `actor`/`cursor` query parameters.
    BadRequest(String),
    /// The wake feed is a local-profile surface.
    Hosted,
    /// The corpus, claims or feed state could not be read.
    Backend(String),
}

fn rejection_response(rejection: WakeRejection) -> Response {
    match rejection {
        WakeRejection::BadRequest(message) => error_response(StatusCode::BAD_REQUEST, &message),
        WakeRejection::Hosted => error_response(
            StatusCode::FORBIDDEN,
            "wake feed is a local-profile surface and refuses in hosted mode",
        ),
        WakeRejection::Backend(message) => {
            error_response(StatusCode::INTERNAL_SERVER_ERROR, &message)
        }
    }
}

fn wake_params(params: &HashMap<String, String>) -> Result<(String, u64), WakeRejection> {
    let actor = params
        .get("actor")
        .filter(|actor| !actor.is_empty())
        .ok_or_else(|| WakeRejection::BadRequest("actor query parameter is required".to_string()))?
        .clone();
    if actor.len() > MAX_WAKE_ACTOR_LEN || actor.chars().any(char::is_control) {
        return Err(WakeRejection::BadRequest("invalid actor".to_string()));
    }
    let cursor = match params.get("cursor") {
        Some(raw) => raw.parse::<u64>().map_err(|_| {
            WakeRejection::BadRequest("cursor must be a non-negative integer".to_string())
        })?,
        None => 0,
    };
    Ok((actor, cursor))
}

fn poll(state: &LocalApiState, actor: &str, cursor: u64) -> Result<WakePollOutcome, WakeRejection> {
    if state.hosted.is_some() {
        return Err(WakeRejection::Hosted);
    }
    let project = state.project.read().expect("project lock").clone();
    poll_project(&project, actor, cursor).map_err(|error| WakeRejection::Backend(error.to_string()))
}

/// The one-fetch document of `GET /api/wake`.
fn poll_document(actor: &str, cursor: u64, outcome: &WakePollOutcome) -> Value {
    match &outcome.poll {
        WakePoll::Ready(events) => json!({
            "actor": actor,
            "cursor": outcome.latest_sequence,
            "coverageComplete": true,
            "events": events.iter().map(crate::watch::WakeEvent::to_json).collect::<Vec<_>>(),
        }),
        WakePoll::UpToDate { .. } => json!({
            "actor": actor,
            "cursor": outcome.latest_sequence,
            "coverageComplete": true,
            "events": [],
        }),
        WakePoll::Gap {
            expected_next,
            earliest_available,
        } => json!({
            "actor": actor,
            "cursor": cursor,
            "coverageComplete": false,
            "events": [],
            "gap": {
                "expectedNext": expected_next,
                "earliestAvailable": earliest_available,
            },
        }),
        WakePoll::Revoked { .. } => json!({
            "actor": actor,
            "cursor": cursor,
            "coverageComplete": true,
            "events": [],
            "revoked": true,
        }),
    }
}

/// One fetch of the wake feed after `cursor`.
pub(super) async fn get_wake(
    Query(params): Query<HashMap<String, String>>,
    State(state): State<LocalApiState>,
) -> Response {
    let (actor, cursor) = match wake_params(&params) {
        Ok(parsed) => parsed,
        Err(rejection) => return rejection_response(rejection),
    };
    match poll(&state, &actor, cursor) {
        Ok(outcome) => json_response(StatusCode::OK, poll_document(&actor, cursor, &outcome)),
        Err(rejection) => rejection_response(rejection),
    }
}

/// Polling state of one wake SSE stream (HDB-369).
struct WakeEventStream {
    state: LocalApiState,
    actor: String,
    cursor: u64,
    started: bool,
    finished: bool,
    pending: VecDeque<Value>,
}

impl WakeEventStream {
    async fn next_event(&mut self) -> Option<SseEvent> {
        if self.finished {
            return None;
        }
        if !self.started {
            self.started = true;
            return Some(SseEvent::default().comment("connected"));
        }
        loop {
            if let Some(document) = self.pending.pop_front() {
                return Some(SseEvent::default().data(document.to_string()));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            // An open stream is a present client (HDB-414): each
            // poll refreshes the `open` activity clock so the idle
            // shutdown never fires while this stream is connected.
            self.state.touch_activity_clock();
            match poll(&self.state, &self.actor, self.cursor) {
                Ok(outcome) => {
                    match outcome.poll {
                        WakePoll::Ready(events) => {
                            self.cursor = outcome.latest_sequence.max(self.cursor);
                            self.pending = events
                                .iter()
                                .map(crate::watch::WakeEvent::to_json)
                                .collect();
                        }
                        WakePoll::UpToDate { .. } => {
                            self.cursor = outcome.latest_sequence.max(self.cursor);
                        }
                        WakePoll::Gap {
                            expected_next,
                            earliest_available,
                        } => {
                            self.cursor = earliest_available.saturating_sub(1);
                            return Some(
                                SseEvent::default().data(
                                    json!({
                                        "kind": "coverage-gap",
                                        "expectedNext": expected_next,
                                        "earliestAvailable": earliest_available,
                                        "coverageComplete": false,
                                    })
                                    .to_string(),
                                ),
                            );
                        }
                        WakePoll::Revoked { actor } => {
                            self.finished = true;
                            return Some(SseEvent::default().data(
                                json!({"kind": "access-revoked", "actor": actor}).to_string(),
                            ));
                        }
                    }
                }
                Err(WakeRejection::Backend(message)) => {
                    self.finished = true;
                    return Some(
                        SseEvent::default()
                            .data(json!({"kind": "wake-error", "message": message}).to_string()),
                    );
                }
                Err(WakeRejection::BadRequest(_)) => {
                    self.finished = true;
                    return None;
                }
                Err(WakeRejection::Hosted) => {
                    self.finished = true;
                    return None;
                }
            }
        }
    }
}

/// Streams the wake feed as server-sent events after `cursor`.
pub(super) async fn get_wake_events(
    Query(params): Query<HashMap<String, String>>,
    State(state): State<LocalApiState>,
) -> Response {
    let (actor, cursor) = match wake_params(&params) {
        Ok(parsed) => parsed,
        Err(rejection) => return rejection_response(rejection),
    };
    if state.hosted.is_some() {
        return rejection_response(WakeRejection::Hosted);
    }
    let stream = futures_util::stream::unfold(
        WakeEventStream {
            state,
            actor,
            cursor,
            started: false,
            finished: false,
            pending: VecDeque::new(),
        },
        |mut stream| async move {
            stream
                .next_event()
                .await
                .map(|event| (Ok::<_, std::convert::Infallible>(event), stream))
        },
    );
    let mut response = Sse::new(stream).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-cache".parse().expect("header"));
    response
}

/// Upgrades to the wake WebSocket after validating the actor.
pub(super) async fn get_wake_ws(
    ws: WebSocketUpgrade,
    Query(params): Query<HashMap<String, String>>,
    State(state): State<LocalApiState>,
) -> Response {
    let (actor, cursor) = match wake_params(&params) {
        Ok(parsed) => parsed,
        Err(rejection) => return rejection_response(rejection),
    };
    if state.hosted.is_some() {
        return rejection_response(WakeRejection::Hosted);
    }
    ws.on_upgrade(move |socket| handle_wake_socket(socket, state, actor, cursor))
}

/// Polls the feed into one wake socket until the client closes,
/// access is revoked or the backend fails.
async fn handle_wake_socket(
    mut socket: axum::extract::ws::WebSocket,
    state: LocalApiState,
    actor: String,
    mut cursor: u64,
) {
    use axum::extract::ws::Message;
    loop {
        // As in the SSE stream: an open socket is a present client.
        state.touch_activity_clock();
        match poll(&state, &actor, cursor) {
            Ok(outcome) => {
                let mut documents: Vec<Value> = Vec::new();
                let mut stop = false;
                match outcome.poll {
                    WakePoll::Ready(events) => {
                        cursor = outcome.latest_sequence.max(cursor);
                        documents = events
                            .iter()
                            .map(crate::watch::WakeEvent::to_json)
                            .collect();
                    }
                    WakePoll::UpToDate { .. } => {
                        cursor = outcome.latest_sequence.max(cursor);
                    }
                    WakePoll::Gap {
                        expected_next,
                        earliest_available,
                    } => {
                        documents.push(json!({
                            "kind": "coverage-gap",
                            "expectedNext": expected_next,
                            "earliestAvailable": earliest_available,
                            "coverageComplete": false,
                        }));
                        cursor = earliest_available.saturating_sub(1);
                    }
                    WakePoll::Revoked { actor } => {
                        documents.push(json!({"kind": "access-revoked", "actor": actor}));
                        stop = true;
                    }
                }
                for document in documents {
                    if socket
                        .send(Message::Text(document.to_string().into()))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                if stop {
                    break;
                }
            }
            Err(WakeRejection::Backend(message)) => {
                let _ = socket
                    .send(Message::Text(
                        json!({"kind": "wake-error", "message": message})
                            .to_string()
                            .into(),
                    ))
                    .await;
                break;
            }
            Err(WakeRejection::BadRequest(_)) | Err(WakeRejection::Hosted) => break,
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(Message::Text(text))) => {
                    if socket.send(Message::Text(format!("pong:{text}").into())).await.is_err() {
                        break;
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(_)) => break,
            },
        }
    }
}
