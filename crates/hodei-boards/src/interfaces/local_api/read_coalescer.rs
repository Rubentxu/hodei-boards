//! In-flight read request coalescing for the local HTTP API.
//!
//! Eliminates redundant simultaneous executions of safe, idempotent startup
//! GET endpoints (for example `/api/version`, `/api/milestones/archived`,
//! `/api/tasks/archived`, `/api/docs/archived`, `/api/decisions/archived`)
//! by sharing one in-flight execution across identical concurrent callers.
//!
//! Strict isolation invariants:
//! - Flights are keyed by `(scope, session, revision, target)`.
//! - Two different scopes, sessions, actors, or revisions never share a flight.
//! - A failed, cancelled, or panicked flight immediately evicts its key so the
//!   next request retries cleanly.
//! - Completed flights are removed immediately from the map (no cross-request
//!   response cache).
//! - Any mutation, source change, or corpus watcher event bumps `revision` and
//!   clears the in-flight map so reads started after invalidation never join
//!   pre-invalidation flights.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::http::{header, HeaderMap, HeaderName, StatusCode};
use axum::response::{IntoResponse, Response};
use hodei_authz::VerifiedContext;
use hodei_boards_backlog::locks::sha256_hex;
use tokio::sync::watch;

/// Header names whose presence isolates one caller session from another in
/// the unauthenticated local profile.
const SESSION_HEADERS: [&str; 4] = ["authorization", "cookie", "x-session-id", "x-hodei-actor"];

/// Key identifying a single in-flight read computation.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct ReadFlightKey {
    pub(super) scope: String,
    pub(super) session: String,
    pub(super) revision: u64,
    pub(super) target: String,
}

/// Snapshot of a buffered HTTP response shared with followers of one flight.
#[derive(Debug, Clone)]
pub(super) struct SharedReadResponse {
    pub(super) status: StatusCode,
    pub(super) headers: HeaderMap,
    pub(super) body: Bytes,
}

impl SharedReadResponse {
    /// Reconstructs an Axum HTTP response from this snapshot.
    pub(super) fn into_response(self) -> Response {
        let mut response = (self.status, self.body).into_response();
        let headers = response.headers_mut();
        for (name, value) in &self.headers {
            if is_hop_by_hop_or_length_header(name) {
                continue;
            }
            headers.append(name.clone(), value.clone());
        }
        response
    }
}

fn is_hop_by_hop_or_length_header(name: &HeaderName) -> bool {
    name == header::CONTENT_LENGTH
        || name == header::TRANSFER_ENCODING
        || name == header::CONNECTION
}

/// Outcome delivered from a flight leader to all attached followers.
#[derive(Debug, Clone)]
pub(super) enum FlightOutcome {
    /// Leader succeeded with a 2xx response.
    Ready(SharedReadResponse),
    /// Leader completed with a non-2xx response. The key has already been
    /// evicted before broadcasting so subsequent requests retry fresh.
    Failed(SharedReadResponse),
    /// Leader was dropped or cancelled before producing a response.
    Aborted,
}

/// Counters exposing coalescing activity for tests and observability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReadCoalescerMetrics {
    /// Current monotonic read revision.
    pub revision: u64,
    /// Number of flights currently in progress.
    pub in_flight: usize,
    /// Total leader executions started.
    pub leader_executions: u64,
    /// Total follower requests coalesced onto an in-flight leader.
    pub coalesced_hits: u64,
    /// Total flights that failed or aborted before completing.
    pub failed_flights: u64,
    /// Total invalidations performed due to mutation or source change.
    pub invalidations: u64,
}

/// Shared coordinator for in-flight GET request coalescing.
#[derive(Clone, Default)]
pub(super) struct ReadCoalescer {
    inner: Arc<ReadCoalescerInner>,
}

#[derive(Default)]
struct ReadCoalescerInner {
    in_flight: Mutex<HashMap<ReadFlightKey, watch::Receiver<Option<FlightOutcome>>>>,
    revision: AtomicU64,
    leader_executions: AtomicU64,
    coalesced_hits: AtomicU64,
    failed_flights: AtomicU64,
    invalidations: AtomicU64,
}

/// Lease acquired from [`ReadCoalescer::acquire`].
pub(super) enum FlightLease {
    /// This caller must execute the underlying handler and publish the result
    /// through the guard.
    Leader(LeaderGuard),
    /// Another identical request is already in flight; await its outcome.
    Follower(watch::Receiver<Option<FlightOutcome>>),
}

/// RAII guard held by a flight leader. Dropping without publishing evicts the
/// key and broadcasts [`FlightOutcome::Aborted`] so followers never hang and
/// retries proceed immediately.
pub(super) struct LeaderGuard {
    coalescer: ReadCoalescer,
    key: ReadFlightKey,
    tx: Option<watch::Sender<Option<FlightOutcome>>>,
    completed: bool,
}

impl LeaderGuard {
    /// Publishes a completed HTTP response. 2xx responses are marked `Ready`;
    /// non-2xx responses are marked `Failed`. In both cases the key is evicted
    /// before notifying followers so future requests run fresh.
    pub(super) fn complete(mut self, response: SharedReadResponse) {
        let is_success = response.status.is_success();
        self.evict_key();
        let outcome = if is_success {
            FlightOutcome::Ready(response)
        } else {
            self.coalescer
                .inner
                .failed_flights
                .fetch_add(1, Ordering::Relaxed);
            FlightOutcome::Failed(response)
        };
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Some(outcome));
        }
        self.completed = true;
    }

    fn evict_key(&self) {
        if let Ok(mut map) = self.coalescer.inner.in_flight.lock() {
            map.remove(&self.key);
        }
    }
}

impl Drop for LeaderGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.evict_key();
            self.coalescer
                .inner
                .failed_flights
                .fetch_add(1, Ordering::Relaxed);
            if let Some(tx) = self.tx.take() {
                let _ = tx.send(Some(FlightOutcome::Aborted));
            }
        }
    }
}

/// Result returned to a follower after awaiting the leader.
#[derive(Debug)]
pub(super) enum FollowerResult {
    Response(SharedReadResponse),
    Aborted,
}

impl ReadCoalescer {
    /// Creates a new coalescer starting at revision 0.
    #[must_use]
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Returns the current monotonic read revision.
    #[must_use]
    pub(super) fn revision(&self) -> u64 {
        self.inner.revision.load(Ordering::Acquire)
    }

    /// Acquires either leadership or a follower subscription for `key`.
    pub(super) fn acquire(&self, key: ReadFlightKey) -> FlightLease {
        let mut map = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(rx) = map.get(&key) {
            self.inner.coalesced_hits.fetch_add(1, Ordering::Relaxed);
            return FlightLease::Follower(rx.clone());
        }
        let (tx, rx) = watch::channel(None);
        map.insert(key.clone(), rx);
        self.inner.leader_executions.fetch_add(1, Ordering::Relaxed);
        FlightLease::Leader(LeaderGuard {
            coalescer: self.clone(),
            key,
            tx: Some(tx),
            completed: false,
        })
    }

    /// Waits for a leader to publish an outcome on `rx`.
    pub(super) async fn wait(mut rx: watch::Receiver<Option<FlightOutcome>>) -> FollowerResult {
        loop {
            let outcome = rx.borrow_and_update().clone();
            if let Some(outcome) = outcome {
                return match outcome {
                    FlightOutcome::Ready(response) | FlightOutcome::Failed(response) => {
                        FollowerResult::Response(response)
                    }
                    FlightOutcome::Aborted => FollowerResult::Aborted,
                };
            }
            if rx.changed().await.is_err() {
                return FollowerResult::Aborted;
            }
        }
    }

    /// Bumps the revision and clears all in-flight entries so subsequent reads
    /// never attach to pre-invalidation flights.
    pub(super) fn invalidate(&self) {
        self.inner.revision.fetch_add(1, Ordering::AcqRel);
        self.inner.invalidations.fetch_add(1, Ordering::Relaxed);
        let mut map = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        map.clear();
    }

    /// Snapshot of current coalescer metrics.
    #[must_use]
    pub(super) fn metrics(&self) -> ReadCoalescerMetrics {
        let in_flight = self
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len();
        ReadCoalescerMetrics {
            revision: self.inner.revision.load(Ordering::Acquire),
            in_flight,
            leader_executions: self.inner.leader_executions.load(Ordering::Relaxed),
            coalesced_hits: self.inner.coalesced_hits.load(Ordering::Relaxed),
            failed_flights: self.inner.failed_flights.load(Ordering::Relaxed),
            invalidations: self.inner.invalidations.load(Ordering::Relaxed),
        }
    }
}

/// Returns `true` when `path` is a safe, side-effect-free GET endpoint that
/// may share an in-flight read flight within the same scope, session, and
/// revision.
///
/// Endpoints that mutate `task_metadata` with call-count semantics (such as
/// `/api/tasks`, `/api/task/{id}`, `/api/search`) are intentionally excluded
/// to preserve oracle `lastModified` behavior.
pub(super) fn is_coalescible_read_path(path: &str) -> bool {
    matches!(
        path,
        "/api/version"
            | "/api/status"
            | "/api/statuses"
            | "/api/config"
            | "/api/decision-statuses"
            | "/api/workspace"
            | "/api/capabilities"
            | "/api/capabilities/discover"
            | "/api/capabilities/describe"
            | "/api/milestones"
            | "/api/milestones/archived"
            | "/api/tasks/archived"
            | "/api/tasks/duplicates"
            | "/api/docs"
            | "/api/docs/archived"
            | "/api/decisions"
            | "/api/decisions/archived"
            | "/api/drafts"
            | "/api/work/saved-queries"
            | "/api/work/projects"
            | "/api/work/projects/detail"
    )
}

/// Builds the caller session isolation key from a verified hosted context or
/// explicit local session/actor headers. Raw credentials are never stored.
pub(super) fn session_isolation_key(
    headers: &HeaderMap,
    verified: Option<&VerifiedContext>,
) -> String {
    if let Some(ctx) = verified {
        let material = format!(
            "{}\0{}",
            ctx.account().as_str(),
            ctx.principal().subject().as_str()
        );
        return format!("hosted:{}", sha256_hex(material.as_bytes()));
    }
    let mut parts = Vec::new();
    for name in SESSION_HEADERS {
        if let Some(value) = headers.get(name).and_then(|v| v.to_str().ok()) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                parts.push(format!("{name}={trimmed}"));
            }
        }
    }
    if parts.is_empty() {
        return "local:anonymous".to_string();
    }
    format!("header:{}", sha256_hex(parts.join("\0").as_bytes()))
}

/// Buffers an Axum response into a shareable snapshot.
pub(super) async fn buffer_response(response: Response) -> Result<SharedReadResponse, Response> {
    let (parts, body) = response.into_parts();
    match axum::body::to_bytes(body, 16 * 1024 * 1024).await {
        Ok(bytes) => Ok(SharedReadResponse {
            status: parts.status,
            headers: parts.headers,
            body: bytes,
        }),
        Err(_) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CONTENT_TYPE, "text/plain;charset=utf-8")],
            "Failed to buffer response",
        )
            .into_response()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn key(scope: &str, session: &str, revision: u64, target: &str) -> ReadFlightKey {
        ReadFlightKey {
            scope: scope.to_string(),
            session: session.to_string(),
            revision,
            target: target.to_string(),
        }
    }

    fn ok_response(body: &'static str) -> SharedReadResponse {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        SharedReadResponse {
            status: StatusCode::OK,
            headers,
            body: Bytes::from_static(body.as_bytes()),
        }
    }

    fn err_response(status: StatusCode, body: &'static str) -> SharedReadResponse {
        SharedReadResponse {
            status,
            headers: HeaderMap::new(),
            body: Bytes::from_static(body.as_bytes()),
        }
    }

    #[tokio::test]
    async fn concurrent_requests_with_same_key_coalesce_to_one_leader() {
        let coalescer = ReadCoalescer::new();
        let flight_key = key("proj-a", "sess-1", 0, "GET /api/version");

        let leader = match coalescer.acquire(flight_key.clone()) {
            FlightLease::Leader(guard) => guard,
            FlightLease::Follower(_) => panic!("first acquire must be leader"),
        };
        let follower_1 = match coalescer.acquire(flight_key.clone()) {
            FlightLease::Follower(rx) => rx,
            FlightLease::Leader(_) => panic!("second acquire must be follower"),
        };
        let follower_2 = match coalescer.acquire(flight_key.clone()) {
            FlightLease::Follower(rx) => rx,
            FlightLease::Leader(_) => panic!("third acquire must be follower"),
        };

        let waiter_1 = tokio::spawn(ReadCoalescer::wait(follower_1));
        let waiter_2 = tokio::spawn(ReadCoalescer::wait(follower_2));

        leader.complete(ok_response(r#"{"version":"1.0"}"#));

        match waiter_1.await.unwrap() {
            FollowerResult::Response(resp) => {
                assert_eq!(resp.status, StatusCode::OK);
                assert_eq!(&resp.body[..], br#"{"version":"1.0"}"#);
            }
            FollowerResult::Aborted => panic!("expected response"),
        }
        match waiter_2.await.unwrap() {
            FollowerResult::Response(resp) => {
                assert_eq!(resp.status, StatusCode::OK);
                assert_eq!(&resp.body[..], br#"{"version":"1.0"}"#);
            }
            FollowerResult::Aborted => panic!("expected response"),
        }

        let metrics = coalescer.metrics();
        assert_eq!(metrics.leader_executions, 1);
        assert_eq!(metrics.coalesced_hits, 2);
        assert_eq!(metrics.in_flight, 0);
    }

    #[tokio::test]
    async fn different_sessions_scopes_or_revisions_never_share_flights() {
        let coalescer = ReadCoalescer::new();
        let k_base = key("proj-a", "sess-1", 0, "GET /api/milestones/archived");
        let k_other_session = key("proj-a", "sess-2", 0, "GET /api/milestones/archived");
        let k_other_scope = key("proj-b", "sess-1", 0, "GET /api/milestones/archived");
        let k_other_revision = key("proj-a", "sess-1", 1, "GET /api/milestones/archived");

        let _l1 = match coalescer.acquire(k_base) {
            FlightLease::Leader(g) => g,
            FlightLease::Follower(_) => panic!("expected leader"),
        };
        let _l2 = match coalescer.acquire(k_other_session) {
            FlightLease::Leader(g) => g,
            FlightLease::Follower(_) => panic!("different session must not coalesce"),
        };
        let _l3 = match coalescer.acquire(k_other_scope) {
            FlightLease::Leader(g) => g,
            FlightLease::Follower(_) => panic!("different scope must not coalesce"),
        };
        let _l4 = match coalescer.acquire(k_other_revision) {
            FlightLease::Leader(g) => g,
            FlightLease::Follower(_) => panic!("different revision must not coalesce"),
        };

        let metrics = coalescer.metrics();
        assert_eq!(metrics.leader_executions, 4);
        assert_eq!(metrics.coalesced_hits, 0);
        assert_eq!(metrics.in_flight, 4);
    }

    #[tokio::test]
    async fn failed_flight_evicts_key_and_allows_immediate_retry() {
        let coalescer = ReadCoalescer::new();
        let flight_key = key("proj-a", "sess-1", 0, "GET /api/decisions/archived");
        let attempts = Arc::new(AtomicUsize::new(0));

        let leader1 = match coalescer.acquire(flight_key.clone()) {
            FlightLease::Leader(g) => g,
            FlightLease::Follower(_) => panic!("expected leader"),
        };
        attempts.fetch_add(1, Ordering::SeqCst);
        let follower = match coalescer.acquire(flight_key.clone()) {
            FlightLease::Follower(rx) => rx,
            FlightLease::Leader(_) => panic!("expected follower"),
        };
        leader1.complete(err_response(StatusCode::INTERNAL_SERVER_ERROR, "boom"));

        match ReadCoalescer::wait(follower).await {
            FollowerResult::Response(resp) => {
                assert_eq!(resp.status, StatusCode::INTERNAL_SERVER_ERROR);
            }
            FollowerResult::Aborted => panic!("expected error response"),
        }

        // Next request must become a fresh leader (retry allowed immediately).
        let leader2 = match coalescer.acquire(flight_key) {
            FlightLease::Leader(g) => g,
            FlightLease::Follower(_) => panic!("retry after failure must be leader"),
        };
        attempts.fetch_add(1, Ordering::SeqCst);
        leader2.complete(ok_response("[]"));

        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        let metrics = coalescer.metrics();
        assert_eq!(metrics.leader_executions, 2);
        assert_eq!(metrics.failed_flights, 1);
        assert_eq!(metrics.in_flight, 0);
    }

    #[tokio::test]
    async fn dropped_leader_aborts_followers_and_releases_key() {
        let coalescer = ReadCoalescer::new();
        let flight_key = key("proj-a", "sess-1", 0, "GET /api/docs/archived");

        let leader = match coalescer.acquire(flight_key.clone()) {
            FlightLease::Leader(g) => g,
            FlightLease::Follower(_) => panic!("expected leader"),
        };
        let follower = match coalescer.acquire(flight_key.clone()) {
            FlightLease::Follower(rx) => rx,
            FlightLease::Leader(_) => panic!("expected follower"),
        };
        drop(leader);

        assert!(matches!(
            ReadCoalescer::wait(follower).await,
            FollowerResult::Aborted
        ));
        assert!(matches!(
            coalescer.acquire(flight_key),
            FlightLease::Leader(_)
        ));
    }

    #[tokio::test]
    async fn invalidate_bumps_revision_and_isolates_new_reads() {
        let coalescer = ReadCoalescer::new();
        let r0 = coalescer.revision();
        let k0 = key("proj-a", "sess-1", r0, "GET /api/milestones/archived");

        let old_leader = match coalescer.acquire(k0) {
            FlightLease::Leader(g) => g,
            FlightLease::Follower(_) => panic!("expected leader"),
        };

        coalescer.invalidate();
        let r1 = coalescer.revision();
        assert_eq!(r1, r0 + 1);

        let k1 = key("proj-a", "sess-1", r1, "GET /api/milestones/archived");
        let new_leader = match coalescer.acquire(k1) {
            FlightLease::Leader(g) => g,
            FlightLease::Follower(_) => panic!("post-invalidation read must be fresh leader"),
        };

        // Old leader finishing after invalidation must not disturb the new leader.
        old_leader.complete(ok_response(r#"[{"id":"old"}]"#));
        assert_eq!(coalescer.metrics().in_flight, 1);

        new_leader.complete(ok_response(r#"[{"id":"new"}]"#));
        assert_eq!(coalescer.metrics().in_flight, 0);
        assert_eq!(coalescer.metrics().invalidations, 1);
    }

    #[test]
    fn session_isolation_key_distinguishes_headers_without_leaking_values() {
        let mut h1 = HeaderMap::new();
        h1.insert("x-session-id", "secret-alpha".parse().unwrap());
        let mut h2 = HeaderMap::new();
        h2.insert("x-session-id", "secret-beta".parse().unwrap());
        let h_empty = HeaderMap::new();

        let k1 = session_isolation_key(&h1, None);
        let k2 = session_isolation_key(&h2, None);
        let k_anon = session_isolation_key(&h_empty, None);

        assert_ne!(k1, k2);
        assert_ne!(k1, k_anon);
        assert!(!k1.contains("secret-alpha"));
        assert!(!k2.contains("secret-beta"));
        assert_eq!(k_anon, "local:anonymous");
    }
}
