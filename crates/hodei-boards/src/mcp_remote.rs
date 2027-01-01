//! Remote MCP over Streamable HTTP for the team server (HDB-295).
//!
//! This transport serves the same MCP protocol as the local stdio
//! surface, but for external clients of the authenticated team
//! process: one endpoint per project scope
//! (`POST /mcp/{account}/{project}`), JSON-RPC 2.0 bodies,
//! `initialize` protocol negotiation, `tools/list`, `tools/call`,
//! `ping`, `notifications/cancelled` and session termination via
//! `DELETE`. A `GET` on the endpoint answers 405: this server does
//! not offer a server-initiated SSE stream (declared limit; the
//! Streamable HTTP contract allows refusing it).
//!
//! Tool execution is not duplicated here: `tools/call` delegates to
//! [`crate::interfaces::mcp::call_hosted_tool`], the hosted entry
//! point over the shared query service, so Cedar scope decisions,
//! withheld-record hygiene and claim semantics stay identical to
//! the hosted HTTP surfaces. The stdio server is untouched and
//! keeps passing independently.
//!
//! Delegated authorization, effective on every request:
//!
//! - Identity: the same bearer scheme as the team server
//!   ([`crate::team_server::DigestAuthenticator`] over the same
//!   digest file), resolved per request so hot revocation applies
//!   immediately.
//! - Origin/Host: when an `Origin` header is present its host must
//!   be loopback, the configured public host, or a declared
//!   `--mcp-allowed-origin`; the `Host` header must name the public
//!   host or a loopback name/address. Anything else is rejected
//!   before authentication work beyond parsing.
//! - Audience: a credential declaring an audience (identity file
//!   column 5) must declare exactly this endpoint's resource
//!   audience; a token issued for another resource is rejected.
//! - Project scope: the path account/project must be the served
//!   account/project, the credential account must match, and a
//!   declared project scope (column 6) must contain the project.
//!   Out-of-scope requests are rejected, never served from another
//!   project.
//! - Sessions: `initialize` mints an `Mcp-Session-Id` bound to the
//!   credential digest, subject, account and project. A session id
//!   presented by a different credential is a foreign session and
//!   is rejected; an unknown id is rejected as well.
//! - Revocation: digests in the shared revocation set fail closed
//!   on the next request, including mid-session, without restart.
//!
//! Every decision appends a correlated receipt (session id,
//! JSON-RPC request id, method, outcome) to the shared audit sink
//! first and then to a bounded in-memory receipt window, so
//! discovery, calls and cancellations stay auditable after the
//! in-memory copy is evicted. The team composition's sink writes
//! JSON lines to a file (or stderr), which is the durable trail;
//! the bounded in-memory stores exist only for short-window
//! correlation and never grow without limit in a long-lived
//! process.
//!
//! Retention (all bounds enforced under [`McpRemoteLimits`]):
//! sessions expire after an idle TTL (a successful authenticated
//! request refreshes them, so a client that disconnects without
//! `DELETE` can resume with the same session id inside the
//! window and must re-`initialize` after it), the session map is
//! capped globally and per credential with oldest-idle eviction,
//! pending cancellations are capped per session with FIFO
//! eviction and consumed when their tool call completes, and the
//! receipt window keeps at most a fixed number of serialized
//! entries. Receipt pages are copied out of the lock as shared
//! serialized strings and parsed by the caller, with both an
//! entry cap and a byte cap verified per page.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use hodei_authz::{
    AccountId, AuthenticationError, Credentials, PrincipalAuthenticator, PrincipalClaims, PrincipalId,
};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_core::SourceId;
use hodei_hrn::Hrn;
use serde_json::{json, Value};

use crate::audit::{AuditRecord, AuditSink};
use crate::hosted::HostedQueryService;
use crate::interfaces::mcp::{call_hosted_tool, HostedToolCall, HostedToolError};
use crate::team_init::{InitialGateOutcome, InitialIdentityGate};
use crate::team_server::{is_revoked, Identities, RevokedDigests};

/// MCP protocol versions negotiated by this endpoint, newest first.
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 2] = ["2025-06-18", "2025-03-26"];

/// Session header defined by the Streamable HTTP transport.
pub const SESSION_HEADER: &str = "mcp-session-id";

/// Retained-receipt bound of the in-memory window. Matches the
/// in-memory audit sink bound (`IN_MEMORY_AUDIT_MAX_RECORDS` in
/// `crate::audit`): a measured receipt serializes to ~174 bytes,
/// so 10,000 retained entries cost ~1.7 MiB as serialized strings
/// (the same entries held as `serde_json::Value` measured
/// ~1.5 KiB each in memory, which is why the window stores the
/// serialized form).
pub const MAX_RETAINED_RECEIPTS: usize = 10_000;

/// Maximum serialized size of one retained receipt. The only
/// unbounded field is the client-supplied JSON-RPC request id;
/// entries beyond this size are retained with the request id
/// replaced by a truncation marker (the audit record, written
/// before the window copy, keeps the full operation key).
pub const MAX_RECEIPT_BYTES: usize = 4_096;

/// Ceiling for [`McpRemoteLimits::session_ttl`]: seven days of
/// idle resumption window at most, sixteen times the default
/// thirty minutes.
pub const MAX_SESSION_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Ceiling for [`McpRemoteLimits::max_sessions`]: sixteen times
/// the default global session cap.
pub const MAX_SESSIONS: usize = 16_384;

/// Ceiling for [`McpRemoteLimits::max_sessions_per_credential`]:
/// thirty-two times the default per-credential cap.
pub const MAX_SESSIONS_PER_CREDENTIAL: usize = 1_024;

/// Ceiling for [`McpRemoteLimits::max_cancelled_per_session`]:
/// four times the default pending-cancellation queue. Each
/// stored marker is additionally byte-bounded (see
/// `cancellation_marker_key`), so this count ceiling and the
/// per-entry byte ceiling bound a session's queue together.
pub const MAX_CANCELLED_PER_SESSION: usize = 1_024;

/// Ceiling for [`McpRemoteLimits::max_receipts`]: ten times the
/// default retained-receipt window ([`MAX_RETAINED_RECEIPTS`]).
pub const MAX_RECEIPTS_LIMIT: usize = 100_000;

/// Ceiling for [`McpRemoteLimits::receipts_page_max_entries`]:
/// four times the default page entry cap.
pub const MAX_RECEIPTS_PAGE_ENTRIES: usize = 1_024;

/// Ceiling for [`McpRemoteLimits::receipts_page_max_bytes`]:
/// sixteen times the default page byte cap.
pub const MAX_RECEIPTS_PAGE_BYTES: usize = 1024 * 1024;

/// Retention bounds for sessions, pending cancellations and the
/// receipt window of one endpoint. Every value is clamped into
/// `[1, MAX_*]` when installed (the TTL into `[1ms,
/// MAX_SESSION_TTL]`), so a zero can never silently mean
/// "unbounded" or "retain nothing" and an absurd value such as
/// `usize::MAX` is never admitted as-is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpRemoteLimits {
    /// Idle session TTL: a session with no successful
    /// authenticated request for this long expires and must be
    /// re-initialized. This is the reconnection/resumption
    /// window for clients that disconnect without `DELETE`.
    pub session_ttl: Duration,
    /// Maximum live sessions across all credentials; overflow
    /// evicts the globally oldest-idle session.
    pub max_sessions: usize,
    /// Maximum live sessions per credential (token digest +
    /// subject); overflow evicts that credential's oldest-idle
    /// session before the global bound applies.
    pub max_sessions_per_credential: usize,
    /// Maximum pending cancellation markers per session; the
    /// oldest marker is evicted FIFO beyond this bound.
    pub max_cancelled_per_session: usize,
    /// Maximum receipts retained in the in-memory window; the
    /// oldest entries are evicted (and counted) beyond it. The
    /// audit sink copy is written first and is not evicted here.
    pub max_receipts: usize,
    /// Maximum entries returned by one receipt page.
    pub receipts_page_max_entries: usize,
    /// Maximum serialized bytes returned by one receipt page. A
    /// single entry larger than this is still returned alone
    /// (flagged via `oversized_entry`) so a cursor can progress;
    /// with the default entry cap of [`MAX_RECEIPT_BYTES`] and
    /// this default, no page ever exceeds the byte bound.
    pub receipts_page_max_bytes: usize,
}

impl Default for McpRemoteLimits {
    fn default() -> Self {
        Self {
            session_ttl: Duration::from_secs(30 * 60),
            max_sessions: 1_024,
            max_sessions_per_credential: 32,
            max_cancelled_per_session: 256,
            max_receipts: MAX_RETAINED_RECEIPTS,
            receipts_page_max_entries: 256,
            receipts_page_max_bytes: 64 * 1024,
        }
    }
}

impl McpRemoteLimits {
    /// Clamps every bound into `[1, MAX_*]` (the TTL into
    /// `[1ms, MAX_SESSION_TTL]`): at least the smallest useful
    /// value, at most the documented ceiling for its field.
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            session_ttl: if self.session_ttl.is_zero() {
                Duration::from_millis(1)
            } else {
                self.session_ttl.min(MAX_SESSION_TTL)
            },
            max_sessions: self.max_sessions.clamp(1, MAX_SESSIONS),
            max_sessions_per_credential: self
                .max_sessions_per_credential
                .clamp(1, MAX_SESSIONS_PER_CREDENTIAL),
            max_cancelled_per_session: self
                .max_cancelled_per_session
                .clamp(1, MAX_CANCELLED_PER_SESSION),
            max_receipts: self.max_receipts.clamp(1, MAX_RECEIPTS_LIMIT),
            receipts_page_max_entries: self
                .receipts_page_max_entries
                .clamp(1, MAX_RECEIPTS_PAGE_ENTRIES),
            receipts_page_max_bytes: self
                .receipts_page_max_bytes
                .clamp(1, MAX_RECEIPTS_PAGE_BYTES),
        }
    }

    fn ttl_millis(&self) -> u64 {
        u64::try_from(self.session_ttl.as_millis()).unwrap_or(u64::MAX)
    }
}

/// Monotonic clock source for session timestamps, in
/// milliseconds. Production uses [`SystemMcpClock`]; tests install
/// a fake they can advance without real waits.
pub trait McpClock: Send + Sync {
    /// Current monotonic time in milliseconds (origin arbitrary,
    /// only differences are meaningful).
    fn now_millis(&self) -> u64;
}

/// [`McpClock`] backed by a process `Instant`.
#[derive(Debug)]
pub struct SystemMcpClock {
    started: Instant,
}

impl SystemMcpClock {
    /// Creates a clock starting at the current instant.
    #[must_use]
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
        }
    }
}

impl Default for SystemMcpClock {
    fn default() -> Self {
        Self::new()
    }
}

impl McpClock for SystemMcpClock {
    fn now_millis(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

/// Configuration and shared state of the remote MCP endpoint.
#[derive(Clone)]
pub struct McpRemoteConfig {
    /// Authenticator port over durable team identity digests; tool
    /// calls re-authenticate through it so revocation and Cedar scope
    /// apply inside the hosted core as well (a one-use initial
    /// credential uses a request-scoped adapter instead of consulting
    /// the gate twice).
    pub authenticator: Arc<dyn PrincipalAuthenticator>,
    /// Loaded team identities (digest lookup, audience, scope).
    pub identities: Arc<Identities>,
    /// Shared hot-revocation set.
    pub revoked: RevokedDigests,
    /// Optional one-use initial identity gate (HDB-423); when set,
    /// it is consulted before durable identities and consumes the
    /// initial secret exactly once per request.
    pub initial_identity: Option<Arc<InitialIdentityGate>>,
    /// Hosted query service behind `tools/call`.
    pub hosted: Arc<HostedQueryService>,
    /// Shared audit sink; one record per endpoint decision.
    pub audit: Arc<dyn AuditSink>,
    /// Served account (path segment and credential account).
    pub account: String,
    /// Served project path segment.
    pub project_id: String,
    /// Served source HRN handed to the hosted tool core.
    pub source_hrn: Hrn,
    /// Served project HRN.
    pub project_hrn: Hrn,
    /// Expected delegated audience (resource identifier).
    pub audience: String,
    /// Public host admitted by the Host/Origin policy.
    pub public_host: String,
    /// Additional declared `Origin` values admitted verbatim.
    pub allowed_origins: Vec<String>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)] // negotiated version and initialized flag are session state kept for audit/enforcement points
struct Session {
    subject: String,
    account: String,
    project_id: String,
    token_digest: String,
    protocol_version: String,
    initialized: bool,
    /// Pending cancellation markers (serialized request ids) in
    /// insertion order; bounded by
    /// `McpRemoteLimits::max_cancelled_per_session` with FIFO
    /// eviction and, per entry, by the [`MAX_RECEIPT_BYTES`]
    /// byte cap via `cancellation_marker_key`. Markers are
    /// consumed when their tool call completes, so a reused
    /// request id in the same session is not cancelled twice
    /// and a marker can never outlive its session into another
    /// session's receipt.
    cancelled: VecDeque<String>,
    created_millis: u64,
    last_seen_millis: u64,
}

/// Canonical stored form of one pending-cancellation marker
/// for a serialized request id. Ids within
/// [`MAX_RECEIPT_BYTES`] are stored verbatim; longer ones are
/// stored as `sha256:<hex digest>` of the full serialized id,
/// so no marker ever retains more than the receipt byte cap
/// (a huge marker collapses to 71 bytes) while distinct huge
/// ids still cancel distinctly. The same normalization runs
/// when recording and when looking up, so a cancellation for
/// an oversized id is consumed by its own call exactly like a
/// small one.
fn cancellation_marker_key(serialized: &str) -> String {
    if serialized.len() <= MAX_RECEIPT_BYTES {
        serialized.to_string()
    } else {
        format!("sha256:{}", sha256_hex(serialized.as_bytes()))
    }
}

impl Session {
    fn is_expired(&self, now_millis: u64, ttl_millis: u64) -> bool {
        now_millis >= self.last_seen_millis.saturating_add(ttl_millis)
    }

    fn belongs_to(&self, auth: &Authenticated) -> bool {
        self.token_digest == auth.token_digest
            && self.subject == auth.subject
            && self.account == auth.account
            && self.project_id == auth.project_id
    }

    fn is_credential(&self, token_digest: &str, subject: &str) -> bool {
        self.token_digest == token_digest && self.subject == subject
    }

    /// Records a pending cancellation; repeats are idempotent
    /// and never refresh the marker's FIFO position. Beyond the
    /// per-session bound the oldest marker is evicted. The key
    /// is byte-normalized through `cancellation_marker_key`, so
    /// retention is bounded per entry as well as by count.
    fn record_cancellation(&mut self, key: String, max_cancelled: usize) {
        let key = cancellation_marker_key(&key);
        if self.cancelled.contains(&key) {
            return;
        }
        self.cancelled.push_back(key);
        while self.cancelled.len() > max_cancelled.max(1) {
            self.cancelled.pop_front();
        }
    }

    /// Consumes the cancellation marker for `key`, if present.
    /// Applies the same byte normalization as recording, so an
    /// oversized id matches its digest marker.
    fn take_cancellation(&mut self, key: &str) -> bool {
        let key = cancellation_marker_key(key);
        if let Some(position) = self.cancelled.iter().position(|pending| pending == &key) {
            self.cancelled.remove(position);
            true
        } else {
            false
        }
    }
}

/// Removes every session idle past the TTL at `now_millis`.
/// Returns how many sessions were removed.
fn purge_expired_sessions(
    sessions: &mut HashMap<String, Session>,
    now_millis: u64,
    ttl_millis: u64,
) -> usize {
    let before = sessions.len();
    sessions.retain(|_, session| !session.is_expired(now_millis, ttl_millis));
    before - sessions.len()
}

/// Evicts the oldest-idle session (smallest `last_seen_millis`,
/// then smallest `created_millis`, then session id) among those
/// matching `predicate`. Returns whether one was evicted.
fn evict_oldest_idle(
    sessions: &mut HashMap<String, Session>,
    predicate: impl Fn(&Session) -> bool,
) -> bool {
    let victim = sessions
        .iter()
        .filter(|(_, session)| predicate(session))
        .min_by(|(left_id, left), (right_id, right)| {
            (left.last_seen_millis, left.created_millis, *left_id).cmp(&(
                right.last_seen_millis,
                right.created_millis,
                *right_id,
            ))
        })
        .map(|(id, _)| id.clone());
    match victim {
        Some(id) => sessions.remove(&id).is_some(),
        None => false,
    }
}

/// One retained receipt: its monotonic sequence number and its
/// serialized JSON form. Storing the serialized string (shared
/// via `Arc`) is what lets a page copy pointer-clone entries
/// under the lock and parse them after releasing it.
#[derive(Debug, Clone)]
struct StoredReceipt {
    seq: u64,
    json: Arc<str>,
}

/// Bounded receipt window: FIFO eviction with an explicit
/// dropped counter, so memory-copy loss is auditable (the audit
/// sink copy is written before eviction, see
/// `McpRemoteState::receipt`).
#[derive(Debug, Default)]
struct ReceiptLog {
    entries: VecDeque<StoredReceipt>,
    dropped: u64,
    appended: u64,
}

/// Raw page pulled from a [`ReceiptLog`] under the lock: shared
/// serialized entries plus the window metadata at copy time.
struct ReceiptPageRaw {
    entries: Vec<StoredReceipt>,
    retained: usize,
    dropped: u64,
    appended: u64,
    truncated: bool,
    oversized_entry: bool,
}

impl ReceiptLog {
    fn push(&mut self, json: Arc<str>, max_receipts: usize) {
        let seq = self.appended;
        self.appended += 1;
        self.entries.push_back(StoredReceipt { seq, json });
        while self.entries.len() > max_receipts.max(1) {
            self.entries.pop_front();
            self.dropped += 1;
        }
    }

    fn oldest_seq(&self) -> u64 {
        self.entries
            .front()
            .map_or(self.appended, |receipt| receipt.seq)
    }

    /// Copies up to `max_entries` shared entries starting at or
    /// after `after_seq`, stopping before the serialized byte
    /// bound would be exceeded. The first entry at or after the
    /// cursor is always included (flagged `oversized_entry` when
    /// it alone exceeds the byte bound) so paging can progress.
    fn page_raw(
        &self,
        after_seq: u64,
        max_entries: usize,
        max_bytes: usize,
    ) -> (ReceiptPageRaw, u64) {
        let oldest = self.oldest_seq();
        let truncated = after_seq < oldest;
        let start_seq = after_seq.max(oldest);
        if start_seq >= self.appended {
            // Cursor at or past the newest entry: empty page,
            // cursor preserved for the caller.
            let next = if after_seq > self.appended {
                after_seq
            } else {
                self.appended
            };
            return (
                ReceiptPageRaw {
                    entries: Vec::new(),
                    retained: self.entries.len(),
                    dropped: self.dropped,
                    appended: self.appended,
                    truncated,
                    oversized_entry: false,
                },
                next,
            );
        }
        let skip = usize::try_from(start_seq - oldest).unwrap_or(usize::MAX);
        let mut entries = Vec::new();
        let mut bytes = 0usize;
        let mut oversized_entry = false;
        for receipt in self.entries.iter().skip(skip) {
            if entries.len() >= max_entries.max(1) {
                break;
            }
            let len = receipt.json.len();
            if !entries.is_empty() && bytes.saturating_add(len) > max_bytes {
                break;
            }
            if entries.is_empty() && len > max_bytes {
                oversized_entry = true;
            }
            bytes = bytes.saturating_add(len);
            entries.push(receipt.clone());
        }
        let next = entries.last().map_or(start_seq, |last| last.seq + 1);
        (
            ReceiptPageRaw {
                entries,
                retained: self.entries.len(),
                dropped: self.dropped,
                appended: self.appended,
                truncated,
                oversized_entry,
            },
            next,
        )
    }
}

/// One page of the retained receipt window, produced by
/// [`McpRemoteState::receipts_page`]. Entries are parsed values;
/// `serialized_bytes` is the exact size of their stored JSON
/// forms (the size a caller emitting this page as JSON would
/// pay, plus array punctuation).
#[derive(Debug, Clone)]
pub struct ReceiptPage {
    /// Receipts in this page, oldest first.
    pub entries: Vec<Value>,
    /// Sequence number of the first entry, when present.
    pub first_seq: Option<u64>,
    /// Cursor for the next page: pass back as `after_seq`.
    /// Preserved unchanged when the page is empty.
    pub next_seq: u64,
    /// Receipts currently retained in the window.
    pub retained: usize,
    /// Receipts evicted from the window so far. Their audit
    /// sink copies were written before eviction.
    pub dropped: u64,
    /// Receipts ever appended (retained + dropped).
    pub appended: u64,
    /// True when the requested cursor already pointed at an
    /// evicted receipt, so the page starts at the oldest
    /// retained entry and unseen evicted entries exist.
    pub truncated: bool,
    /// True when the first entry alone exceeded the page byte
    /// bound and was returned alone so paging could progress.
    /// Impossible under the default limits (entry cap below the
    /// page byte cap).
    pub oversized_entry: bool,
    /// Sum of the serialized sizes of `entries`.
    pub serialized_bytes: usize,
}

/// Mutable stores shared by every clone of [`McpRemoteState`]
/// (router clones included, so composition-time clock/limit
/// swaps apply to the serving router too).
struct SharedState {
    sessions: Mutex<HashMap<String, Session>>,
    receipts: Mutex<ReceiptLog>,
    counter: AtomicU64,
    clock: Mutex<Arc<dyn McpClock>>,
    limits: Mutex<McpRemoteLimits>,
}

/// Shared remote-MCP state: configuration plus the bounded
/// session store and receipt window behind interior locks.
#[derive(Clone)]
pub struct McpRemoteState {
    config: McpRemoteConfig,
    shared: Arc<SharedState>,
}

impl McpRemoteState {
    /// Builds the state from validated composed configuration,
    /// with the system clock and default [`McpRemoteLimits`].
    #[must_use]
    pub fn new(config: McpRemoteConfig) -> Self {
        Self {
            config,
            shared: Arc::new(SharedState {
                sessions: Mutex::new(HashMap::new()),
                receipts: Mutex::new(ReceiptLog::default()),
                counter: AtomicU64::new(0),
                clock: Mutex::new(Arc::new(SystemMcpClock::new())),
                limits: Mutex::new(McpRemoteLimits::default()),
            }),
        }
    }

    /// Installs the clock used for session timestamps. Intended
    /// for composition and tests (a fake clock); safe to call on
    /// any clone because every clone shares the same store.
    pub fn set_clock(&self, clock: Arc<dyn McpClock>) {
        if let Ok(mut slot) = self.shared.clock.lock() {
            *slot = clock;
        }
    }

    /// Installs retention limits (normalized into `[1, MAX_*]`
    /// per bound; see [`McpRemoteLimits::normalized`]). Intended
    /// for composition and tests; safe to call on any clone.
    pub fn set_limits(&self, limits: McpRemoteLimits) {
        if let Ok(mut slot) = self.shared.limits.lock() {
            *slot = limits.normalized();
        }
    }

    /// Retention limits currently in force.
    #[must_use]
    pub fn limits(&self) -> McpRemoteLimits {
        self.shared
            .limits
            .lock()
            .map_or_else(|_| McpRemoteLimits::default(), |limits| limits.clone())
    }

    /// Number of live sessions currently stored (expired ones
    /// are purged on the next session operation).
    #[must_use]
    pub fn active_sessions(&self) -> usize {
        self.shared
            .sessions
            .lock()
            .map_or(0, |sessions| sessions.len())
    }

    fn now_millis(&self) -> u64 {
        let clock = self.shared.clock.lock().map_or_else(
            |_| Arc::new(SystemMcpClock::new()) as Arc<dyn McpClock>,
            |slot| Arc::clone(&slot),
        );
        clock.now_millis()
    }

    /// Pulls a raw page (shared serialized entries) out from
    /// under the receipt lock. The lock is held only to
    /// `Arc`-clone the page's entries; parsing happens in the
    /// caller outside the critical section.
    fn receipts_page_raw(
        &self,
        after_seq: u64,
        max_entries: usize,
        max_bytes: usize,
    ) -> (ReceiptPageRaw, u64) {
        match self.shared.receipts.lock() {
            Ok(log) => log.page_raw(after_seq, max_entries, max_bytes),
            Err(_) => (
                ReceiptPageRaw {
                    entries: Vec::new(),
                    retained: 0,
                    dropped: 0,
                    appended: 0,
                    truncated: false,
                    oversized_entry: false,
                },
                after_seq,
            ),
        }
    }

    fn page_from_raw(raw: ReceiptPageRaw, next_seq: u64) -> ReceiptPage {
        let mut serialized_bytes = 0usize;
        let mut first_seq = None;
        let mut entries = Vec::with_capacity(raw.entries.len());
        for stored in &raw.entries {
            serialized_bytes = serialized_bytes.saturating_add(stored.json.len());
            if first_seq.is_none() {
                first_seq = Some(stored.seq);
            }
            entries.push(serde_json::from_str::<Value>(&stored.json).unwrap_or(Value::Null));
        }
        ReceiptPage {
            entries,
            first_seq,
            next_seq,
            retained: raw.retained,
            dropped: raw.dropped,
            appended: raw.appended,
            truncated: raw.truncated,
            oversized_entry: raw.oversized_entry,
            serialized_bytes,
        }
    }

    /// One bounded page of the retained receipt window starting
    /// at or after `after_seq` (pass a previous page's
    /// `next_seq` to continue, or 0 for the oldest retained
    /// entry). `limit` is clamped to the configured page entry
    /// cap; the page also stops at the configured serialized
    /// byte cap, verified in `serialized_bytes`. Entries are
    /// `Arc`-copied under the lock and parsed outside it, so
    /// the critical section never holds parsed values or a
    /// full-window clone.
    #[must_use]
    pub fn receipts_page(&self, after_seq: u64, limit: usize) -> ReceiptPage {
        let limits = self.limits();
        let max_entries = limit.min(limits.receipts_page_max_entries);
        if max_entries == 0 {
            // Empty request: no entries, and the cursor advances
            // only past already-evicted receipts (a cursor ahead
            // of the window is preserved untouched).
            let (raw, _) = self.receipts_page_raw(after_seq, 1, usize::MAX);
            let oldest = raw.appended.saturating_sub(raw.retained as u64);
            return Self::page_from_raw(
                ReceiptPageRaw {
                    entries: Vec::new(),
                    retained: raw.retained,
                    dropped: raw.dropped,
                    appended: raw.appended,
                    truncated: raw.truncated,
                    oversized_entry: false,
                },
                after_seq.max(oldest),
            );
        }
        let (raw, next) =
            self.receipts_page_raw(after_seq, max_entries, limits.receipts_page_max_bytes);
        Self::page_from_raw(raw, next)
    }

    /// Snapshot of the retained receipt window (one entry per
    /// endpoint decision, including cancellations), oldest
    /// first and bounded by `max_receipts`. Built from shared
    /// serialized entries parsed outside the lock; prefer
    /// [`Self::receipts_page`] for large windows.
    #[must_use]
    pub fn receipts(&self) -> Vec<Value> {
        let (raw, _) = self.receipts_page_raw(0, usize::MAX, usize::MAX);
        Self::page_from_raw(raw, 0).entries
    }

    /// Expected audience of this endpoint.
    #[must_use]
    pub fn audience(&self) -> &str {
        &self.config.audience
    }

    /// Records one endpoint decision. The audit sink copy is
    /// written first (the durable trail in the team
    /// composition); only then does the bounded in-memory window
    /// retain its serialized copy, evicting the oldest entries
    /// if the window is full. An evicted receipt therefore
    /// always has its audit record already delivered.
    fn receipt(
        &self,
        subject: Option<&str>,
        session_id: Option<&str>,
        request_id: Option<&Value>,
        method: &str,
        outcome: &str,
    ) {
        let record = AuditRecord {
            action: "mcp_remote".to_string(),
            actor: subject.unwrap_or("anonymous").to_string(),
            actor_kind: "verified",
            tenant: self.config.account.clone(),
            source: SourceId::new(self.config.source_hrn.resource_path().to_string()).ok(),
            outcome: outcome.to_string(),
            event_id: None,
            operation_key: Some(format!(
                "mcp-remote:{}:{}",
                session_id.unwrap_or("-"),
                request_id.map_or_else(|| "-".to_string(), Value::to_string)
            )),
            confirmed_commit: None,
            confirmed_ref: None,
            policy_revision: None,
        };
        self.config.audit.record(record);
        let entry = json!({
            "surface": "mcp-remote",
            "subject": subject,
            "sessionId": session_id,
            "requestId": request_id,
            "method": method,
            "outcome": outcome,
        });
        let serialized = serialize_receipt_capped(entry);
        let max_receipts = self.limits().max_receipts;
        if let Ok(mut log) = self.shared.receipts.lock() {
            log.push(Arc::from(serialized), max_receipts);
        }
    }

    /// Inserts a freshly minted session, first purging expired
    /// sessions and then evicting oldest-idle sessions to honor
    /// the per-credential and global caps. Returns false only
    /// when the store lock is poisoned.
    fn insert_session(&self, session_id: String, session: Session) -> bool {
        let limits = self.limits();
        let now = self.now_millis();
        let Ok(mut sessions) = self.shared.sessions.lock() else {
            return false;
        };
        purge_expired_sessions(&mut sessions, now, limits.ttl_millis());
        let credential_sessions = sessions
            .values()
            .filter(|existing| existing.is_credential(&session.token_digest, &session.subject))
            .count();
        let mut credential_count = credential_sessions;
        while credential_count >= limits.max_sessions_per_credential.max(1) {
            let digest = session.token_digest.clone();
            let subject = session.subject.clone();
            if !evict_oldest_idle(&mut sessions, |existing| {
                existing.is_credential(&digest, &subject)
            }) {
                break;
            }
            credential_count -= 1;
        }
        while sessions.len() >= limits.max_sessions.max(1) {
            if !evict_oldest_idle(&mut sessions, |_| true) {
                break;
            }
        }
        sessions.insert(session_id, session);
        true
    }

    /// Removes a session (explicit `DELETE` close). Expired
    /// sessions are purged first, so closing an already-expired
    /// id behaves exactly like closing an unknown one elsewhere.
    fn close_session(&self, session_id: &str) {
        let limits = self.limits();
        let now = self.now_millis();
        if let Ok(mut sessions) = self.shared.sessions.lock() {
            purge_expired_sessions(&mut sessions, now, limits.ttl_millis());
            sessions.remove(session_id);
        }
    }

    /// Consumes the pending cancellation marker for `key` in
    /// the named session; true when a marker was present.
    fn take_cancellation(&self, session_id: &str, key: &str) -> bool {
        self.shared.sessions.lock().map_or(false, |mut sessions| {
            sessions
                .get_mut(session_id)
                .map_or(false, |session| session.take_cancellation(key))
        })
    }

    fn mint_session_id(&self, subject: &str, digest: &str) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let counter = self.shared.counter.fetch_add(1, Ordering::Relaxed);
        let seed = format!(
            "{subject}:{digest}:{nanos}:{counter}:{}",
            std::process::id()
        );
        sha256_hex(seed.as_bytes())[..32].to_string()
    }
}

/// Serializes one receipt entry for the in-memory window,
/// capping its size at [`MAX_RECEIPT_BYTES`]. Only the
/// client-supplied request id can push an entry past the cap;
/// such entries keep every other field and replace the request
/// id with a truncation marker (the audit record, already
/// written, retains the full operation key).
fn serialize_receipt_capped(mut entry: Value) -> String {
    let serialized = entry.to_string();
    if serialized.len() <= MAX_RECEIPT_BYTES {
        return serialized;
    }
    if let Some(object) = entry.as_object_mut() {
        object.insert(
            "requestId".to_string(),
            Value::String("<truncated>".to_string()),
        );
    }
    let truncated = entry.to_string();
    if truncated.len() <= MAX_RECEIPT_BYTES {
        return truncated;
    }
    // Subject or session id alone past the cap: keep the window
    // entry bound absolute with a minimal stub.
    json!({"surface": "mcp-remote", "outcome": "truncated"}).to_string()
}

/// Builds the remote MCP router mounted on the team public router.
#[must_use]
pub fn router(state: McpRemoteState) -> Router {
    Router::new()
        .route(
            "/mcp/{account}/{project}",
            post(handle_post).get(handle_get).delete(handle_delete),
        )
        .with_state(state)
}

fn json_response(status: StatusCode, value: Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        value.to_string(),
    )
        .into_response()
}

fn rpc_error(status: StatusCode, id: Option<Value>, code: i64, message: &str) -> Response {
    json_response(
        status,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": code, "message": message},
        }),
    )
}

fn is_loopback_host(host: &str) -> bool {
    let name = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    name.eq_ignore_ascii_case("localhost")
        || name == "::1"
        || name
            .parse::<std::net::Ipv4Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

/// Admits an `Origin` host part: loopback, the public host, or a
/// declared extra origin (matched on the full origin value or on
/// its host part).
fn origin_admitted(state: &McpRemoteState, origin: &str) -> bool {
    if state
        .config
        .allowed_origins
        .iter()
        .any(|allowed| allowed == origin)
    {
        return true;
    }
    let host = origin
        .split("://")
        .nth(1)
        .unwrap_or(origin)
        .split('/')
        .next()
        .unwrap_or(origin);
    let host_no_port = host
        .rsplit_once(':')
        .filter(|(head, port)| {
            !head.ends_with(']') && port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty()
        })
        .map_or(host, |(head, _)| head);
    let host_only = host_no_port
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host_no_port);
    is_loopback_host(host_only)
        || host_only.eq_ignore_ascii_case(&state.config.public_host)
        || state
            .config
            .allowed_origins
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(host))
}

fn host_admitted(state: &McpRemoteState, host_header: &str) -> bool {
    let host = host_header.split(',').next().unwrap_or(host_header).trim();
    let host_no_port = host
        .rsplit_once(':')
        .filter(|(head, port)| {
            !head.ends_with(']') && port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty()
        })
        .map_or(host, |(head, _)| head);
    let host_only = host_no_port
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host_no_port);
    is_loopback_host(host_only) || host_only.eq_ignore_ascii_case(&state.config.public_host)
}

struct Authenticated {
    subject: String,
    account: String,
    project_id: String,
    token_digest: String,
    raw_token: String,
    /// Authenticated through the one-use initial gate on this request.
    initial: bool,
}

/// Request-scoped authenticator carrying the principal already
/// authorized by `authorize`. It lets a one-use initial credential
/// reach the hosted tool core in the same request that consumed the
/// gate without consulting (and re-consuming) the gate again.
struct RequestClaimsAuthenticator {
    token_digest: String,
    claims: PrincipalClaims,
}

#[async_trait::async_trait]
impl PrincipalAuthenticator for RequestClaimsAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        match credentials {
            Credentials::Bearer(token)
                if !token.is_empty() && sha256_hex(token.as_bytes()) == self.token_digest =>
            {
                Ok(self.claims.clone())
            }
            _ => Err(AuthenticationError::InvalidCredentials),
        }
    }
}

/// Outcome of the pre-dispatch authorization pipeline.
enum Gate {
    Ok(Authenticated),
    Reject(Response),
}

fn bearer_token(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Runs origin/host policy, credential authentication, revocation,
/// audience and project-scope checks. `account`/`project_id` come
/// from the path; the credential account must match the path and
/// the served scope, and path project must be the served project.
fn authorize(
    state: &McpRemoteState,
    headers: &HeaderMap,
    account: &str,
    project_id: &str,
    session_id: Option<&str>,
    request_id: Option<&Value>,
    method: &str,
) -> Gate {
    let reject = |status: StatusCode,
                  outcome: &'static str,
                  code: i64,
                  message: &str,
                  subject: Option<String>| {
        state.receipt(subject.as_deref(), session_id, request_id, method, outcome);
        Gate::Reject(rpc_error(status, request_id.cloned(), code, message))
    };
    if let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    {
        if !origin_admitted(state, origin) {
            return reject(
                StatusCode::FORBIDDEN,
                "origin_rejected",
                -32000,
                "origin not admitted",
                None,
            );
        }
    }
    if let Some(host) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    {
        if !host_admitted(state, host) {
            return reject(
                StatusCode::FORBIDDEN,
                "host_rejected",
                -32000,
                "host not admitted",
                None,
            );
        }
    }
    if account != state.config.account || project_id != state.config.project_id {
        return reject(
            StatusCode::NOT_FOUND,
            "unknown_scope",
            -32000,
            "unknown MCP scope",
            None,
        );
    }
    let Some(raw_token) = bearer_token(headers) else {
        return reject(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            -32001,
            "missing bearer credential",
            None,
        );
    };
    let digest = sha256_hex(raw_token.as_bytes());
    if is_revoked(&state.config.revoked, &digest) {
        return reject(
            StatusCode::UNAUTHORIZED,
            "revoked",
            -32001,
            "credential revoked",
            None,
        );
    }
    let mut initial_credential = false;
    let (subject, credential_account, allows_audience, allows_project) =
        if let Some(gate) = &state.config.initial_identity {
            match gate.check_and_consume(&digest, crate::team_init::unix_now_seconds()) {
                InitialGateOutcome::Consumed => {
                    initial_credential = true;
                    (gate.subject(), gate.account().to_string(), true, true)
                }
                InitialGateOutcome::Used => {
                    return reject(
                        StatusCode::UNAUTHORIZED,
                        "credential_used",
                        -32001,
                        "initial credential already used",
                        None,
                    );
                }
                InitialGateOutcome::Expired => {
                    return reject(
                        StatusCode::UNAUTHORIZED,
                        "credential_expired",
                        -32001,
                        "initial credential expired",
                        None,
                    );
                }
                InitialGateOutcome::Unavailable(_) => {
                    return reject(
                        StatusCode::UNAUTHORIZED,
                        "credential_unavailable",
                        -32001,
                        "initial credential state unavailable",
                        None,
                    );
                }
                InitialGateOutcome::NotInitial => {
                    let Some(identity) = state.config.identities.user_by_digest(&digest) else {
                        return reject(
                            StatusCode::UNAUTHORIZED,
                            "unauthenticated",
                            -32001,
                            "invalid bearer credential",
                            None,
                        );
                    };
                    (
                        identity.subject.clone(),
                        identity.account.clone(),
                        identity.allows_audience(&state.config.audience),
                        identity.allows_project(project_id),
                    )
                }
            }
        } else {
            let Some(identity) = state.config.identities.user_by_digest(&digest) else {
                return reject(
                    StatusCode::UNAUTHORIZED,
                    "unauthenticated",
                    -32001,
                    "invalid bearer credential",
                    None,
                );
            };
            (
                identity.subject.clone(),
                identity.account.clone(),
                identity.allows_audience(&state.config.audience),
                identity.allows_project(project_id),
            )
        };
    if credential_account != account {
        return reject(
            StatusCode::FORBIDDEN,
            "account_mismatch",
            -32000,
            "credential account does not match the requested scope",
            Some(subject),
        );
    }
    if !allows_audience {
        return reject(
            StatusCode::FORBIDDEN,
            "audience_rejected",
            -32000,
            "credential audience does not match this resource",
            Some(subject),
        );
    }
    if !allows_project {
        return reject(
            StatusCode::FORBIDDEN,
            "project_out_of_scope",
            -32000,
            "credential is not scoped to this project",
            Some(subject),
        );
    }
    Gate::Ok(Authenticated {
        subject,
        account: account.to_string(),
        project_id: project_id.to_string(),
        token_digest: digest,
        raw_token,
        initial: initial_credential,
    })
}

fn negotiate_version(requested: Option<&str>) -> String {
    match requested {
        Some(version) if SUPPORTED_PROTOCOL_VERSIONS.contains(&version) => version.to_string(),
        _ => SUPPORTED_PROTOCOL_VERSIONS[0].to_string(),
    }
}

fn server_info() -> Value {
    json!({"name": "hodei-boards", "version": env!("CARGO_PKG_VERSION")})
}

/// Hosted tool declarations for `tools/list`: the same names the
/// hosted core in `interfaces::mcp` executes, with minimal typed
/// schemas. Execution stays in the core; this only advertises it.
fn hosted_tools() -> Value {
    let tool = |name: &str, description: &str, properties: Value| {
        json!({
            "name": name,
            "description": description,
            "inputSchema": {
                "type": "object",
                "properties": properties,
                "additionalProperties": true,
            },
        })
    };
    json!({"tools": [
        tool("task_search", "Search tasks in the scoped project corpus.", json!({"query": {"type": "string"}})),
        tool("board_cards", "Read one cursor page of board cards in the scoped corpus through the shared query core (HDB-362); same sequence as the GUI board for the same query and snapshot.", json!({"statusId": {"type": "string"}, "limit": {"type": "integer"}, "after": {"type": "string"}})),
        tool("history_tasks", "Read one cursor page of finished work in the scoped corpus through the shared query core (HDB-362); same sequence as the GUI history for the same query and snapshot.", json!({"scope": {"type": "string"}, "from": {"type": "string"}, "until": {"type": "string"}, "q": {"type": "string"}, "assignee": {"type": "string"}, "tag": {"type": "string"}, "milestone": {"type": "string"}, "unknownDate": {"type": "boolean"}, "tzOffsetMinutes": {"type": "integer"}, "limit": {"type": "integer"}, "after": {"type": "string"}})),
        tool("document_search", "Search documents and decisions in the scoped corpus.", json!({"query": {"type": "string"}})),
        tool("get_task", "Read one visible task by id.", json!({"taskId": {"type": "string"}})),
        tool("task_evidence_list", "List evidence records of one visible task.", json!({"taskId": {"type": "string"}})),
        tool("task_context_capsule", "Build a budget-bounded context capsule for one visible task.", json!({"taskId": {"type": "string"}})),
        tool("counts", "Task counts by status and priority for the scoped corpus.", json!({})),
        tool("diagnostics", "Effective policy bundle diagnostic.", json!({})),
        tool("task_explain_eligibility", "Explain claim eligibility of one task.", json!({"taskId": {"type": "string"}})),
        tool("task_semantic_explain", "Explain the semantic neighbourhood of one task.", json!({"taskId": {"type": "string"}})),
        tool("task_claim", "Claim one visible task.", json!({"taskId": {"type": "string"}})),
        tool("task_renew", "Renew a claim generation held by the caller.", json!({"taskId": {"type": "string"}, "generation": {"type": "integer"}})),
        tool("task_release", "Release a claim generation held by the caller.", json!({"taskId": {"type": "string"}, "generation": {"type": "integer"}})),
    ]})
}

fn tool_result(value: Value) -> Value {
    json!({
        "content": [{"type": "text", "text": value.to_string()}],
        "structuredContent": value,
        "isError": false,
    })
}

fn tool_error_result(message: String) -> Value {
    json!({
        "content": [{"type": "text", "text": message}],
        "isError": true,
    })
}

/// Whether a presented session id is live and owned, foreign,
/// or unknown/expired at check time.
enum SessionGate {
    Owned,
    Foreign,
    Unknown,
}

/// Verifies that `session_id` names a live session owned by this
/// credential, refreshing its idle TTL on success. Expired
/// sessions are purged and reported unknown; a foreign
/// presentation neither refreshes nor removes the victim
/// session. The check reads fields in place under the lock —
/// the session (including its cancellation queue) is never
/// cloned. Returns the rejection response on failure.
fn check_session(
    state: &McpRemoteState,
    auth: &Authenticated,
    session_id: Option<&str>,
    request_id: Option<&Value>,
    method: &str,
) -> Result<String, Response> {
    let reject = |status: StatusCode, outcome: &'static str, message: &str| {
        state.receipt(Some(&auth.subject), session_id, request_id, method, outcome);
        rpc_error(status, request_id.cloned(), -32002, message)
    };
    let Some(session_id) = session_id else {
        return Err(reject(
            StatusCode::NOT_FOUND,
            "session_missing",
            "missing Mcp-Session-Id header",
        ));
    };
    let limits = state.limits();
    let now = state.now_millis();
    let gate = {
        let Ok(mut sessions) = state.shared.sessions.lock() else {
            return Err(reject(
                StatusCode::NOT_FOUND,
                "session_unknown",
                "unknown session",
            ));
        };
        purge_expired_sessions(&mut sessions, now, limits.ttl_millis());
        match sessions.get_mut(session_id) {
            Some(session) if session.belongs_to(auth) => {
                session.last_seen_millis = now;
                SessionGate::Owned
            }
            Some(_) => SessionGate::Foreign,
            None => SessionGate::Unknown,
        }
    };
    match gate {
        SessionGate::Owned => Ok(session_id.to_string()),
        SessionGate::Foreign => Err(reject(
            StatusCode::FORBIDDEN,
            "foreign_session",
            "session belongs to another credential",
        )),
        SessionGate::Unknown => Err(reject(
            StatusCode::NOT_FOUND,
            "session_unknown",
            "unknown session",
        )),
    }
}

async fn handle_get(
    State(state): State<McpRemoteState>,
    Path((account, project)): Path<(String, String)>,
) -> Response {
    state.receipt(None, None, None, "GET", "method_not_allowed");
    let _ = (account, project);
    rpc_error(
        StatusCode::METHOD_NOT_ALLOWED,
        None,
        -32600,
        "server-initiated GET stream not offered by this endpoint",
    )
}

async fn handle_delete(
    State(state): State<McpRemoteState>,
    Path((account, project)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    let session_header = headers
        .get(SESSION_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    match authorize(
        &state,
        &headers,
        &account,
        &project,
        session_header.as_deref(),
        None,
        "DELETE",
    ) {
        Gate::Reject(response) => response,
        Gate::Ok(auth) => {
            match check_session(&state, &auth, session_header.as_deref(), None, "DELETE") {
                Err(response) => response,
                Ok(session_id) => {
                    state.close_session(&session_id);
                    state.receipt(
                        Some(&auth.subject),
                        Some(&session_id),
                        None,
                        "DELETE",
                        "session_terminated",
                    );
                    StatusCode::OK.into_response()
                }
            }
        }
    }
}

async fn handle_post(
    State(state): State<McpRemoteState>,
    Path((account, project)): Path<(String, String)>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if let Some(accept) = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()) {
        let admitted = accept.contains("application/json")
            || accept.contains("text/event-stream")
            || accept.contains("*/*");
        if !admitted {
            state.receipt(None, None, None, "", "accept_rejected");
            return rpc_error(
                StatusCode::NOT_ACCEPTABLE,
                None,
                -32600,
                "Accept must include application/json or text/event-stream",
            );
        }
    }
    let message: Value = match serde_json::from_slice(&body) {
        Ok(value @ Value::Object(_)) => value,
        _ => {
            state.receipt(None, None, None, "", "invalid_request");
            return rpc_error(
                StatusCode::BAD_REQUEST,
                None,
                -32700,
                "expected a single JSON-RPC object",
            );
        }
    };
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let request_id = message.get("id").cloned();
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let session_header = headers
        .get(SESSION_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);

    if method == "initialize" {
        return handle_initialize(
            &state,
            &headers,
            &account,
            &project,
            request_id.as_ref(),
            &params,
        )
        .await;
    }

    let auth = match authorize(
        &state,
        &headers,
        &account,
        &project,
        session_header.as_deref(),
        request_id.as_ref(),
        &method,
    ) {
        Gate::Ok(auth) => auth,
        Gate::Reject(response) => return response,
    };

    // Notifications need no response body (202), but they still go
    // through session ownership: a foreign session cannot cancel
    // or mark-initialized another client's work.
    if request_id.is_none() {
        if let Err(response) =
            check_session(&state, &auth, session_header.as_deref(), None, &method)
        {
            return response;
        }
        let session_id = session_header.clone().unwrap_or_default();
        match method.as_str() {
            "notifications/initialized" => {
                if let Ok(mut sessions) = state.shared.sessions.lock() {
                    if let Some(session) = sessions.get_mut(&session_id) {
                        session.initialized = true;
                    }
                }
                state.receipt(
                    Some(&auth.subject),
                    Some(&session_id),
                    None,
                    &method,
                    "initialized",
                );
            }
            "notifications/cancelled" => {
                let cancelled = params.get("requestId").cloned().unwrap_or(Value::Null);
                let max_cancelled = state.limits().max_cancelled_per_session;
                if let Ok(mut sessions) = state.shared.sessions.lock() {
                    if let Some(session) = sessions.get_mut(&session_id) {
                        session.record_cancellation(cancelled.to_string(), max_cancelled);
                    }
                }
                state.receipt(
                    Some(&auth.subject),
                    Some(&session_id),
                    Some(&cancelled),
                    &method,
                    "cancelled",
                );
            }
            _ => {
                state.receipt(
                    Some(&auth.subject),
                    Some(&session_id),
                    None,
                    &method,
                    "notification_ignored",
                );
            }
        }
        return StatusCode::ACCEPTED.into_response();
    }

    let session_id = match check_session(
        &state,
        &auth,
        session_header.as_deref(),
        request_id.as_ref(),
        &method,
    ) {
        Ok(id) => id,
        Err(response) => return response,
    };

    if let Some(version) = headers
        .get("mcp-protocol-version")
        .and_then(|v| v.to_str().ok())
    {
        if !SUPPORTED_PROTOCOL_VERSIONS.contains(&version) {
            // The call completes here as an error and is never
            // dispatched; consume its cancellation marker like
            // every other completion branch, so a reused request
            // id is not cancelled by this stale marker later.
            let cancelled_key = request_id
                .as_ref()
                .map_or_else(|| "-".into(), Value::to_string);
            let _ = state.take_cancellation(&session_id, &cancelled_key);
            state.receipt(
                Some(&auth.subject),
                Some(&session_id),
                request_id.as_ref(),
                &method,
                "protocol_version_rejected",
            );
            return rpc_error(
                StatusCode::BAD_REQUEST,
                request_id,
                -32602,
                "unsupported MCP protocol version",
            );
        }
    }

    match method.as_str() {
        "ping" => {
            state.receipt(
                Some(&auth.subject),
                Some(&session_id),
                request_id.as_ref(),
                &method,
                "allowed",
            );
            json_response(
                StatusCode::OK,
                json!({"jsonrpc": "2.0", "id": request_id, "result": {}}),
            )
        }
        "tools/list" => {
            state.receipt(
                Some(&auth.subject),
                Some(&session_id),
                request_id.as_ref(),
                &method,
                "allowed",
            );
            json_response(
                StatusCode::OK,
                json!({"jsonrpc": "2.0", "id": request_id, "result": hosted_tools()}),
            )
        }
        "resources/list" => {
            state.receipt(
                Some(&auth.subject),
                Some(&session_id),
                request_id.as_ref(),
                &method,
                "allowed",
            );
            json_response(
                StatusCode::OK,
                json!({"jsonrpc": "2.0", "id": request_id, "result": {"resources": []}}),
            )
        }
        "prompts/list" => {
            state.receipt(
                Some(&auth.subject),
                Some(&session_id),
                request_id.as_ref(),
                &method,
                "allowed",
            );
            json_response(
                StatusCode::OK,
                json!({"jsonrpc": "2.0", "id": request_id, "result": {"prompts": []}}),
            )
        }
        "tools/call" => handle_tool_call(&state, &auth, &session_id, request_id, &params).await,
        _ => {
            state.receipt(
                Some(&auth.subject),
                Some(&session_id),
                request_id.as_ref(),
                &method,
                "method_not_found",
            );
            rpc_error(StatusCode::OK, request_id, -32601, "Method not found")
        }
    }
}

async fn handle_initialize(
    state: &McpRemoteState,
    headers: &HeaderMap,
    account: &str,
    project: &str,
    request_id: Option<&Value>,
    params: &Value,
) -> Response {
    let auth = match authorize(
        state,
        headers,
        account,
        project,
        None,
        request_id,
        "initialize",
    ) {
        Gate::Ok(auth) => auth,
        Gate::Reject(response) => return response,
    };
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    let negotiated = negotiate_version(requested);
    let session_id = state.mint_session_id(&auth.subject, &auth.token_digest);
    let now = state.now_millis();
    let inserted = state.insert_session(
        session_id.clone(),
        Session {
            subject: auth.subject.clone(),
            account: auth.account.clone(),
            project_id: auth.project_id.clone(),
            token_digest: auth.token_digest.clone(),
            protocol_version: negotiated.clone(),
            initialized: false,
            cancelled: VecDeque::new(),
            created_millis: now,
            last_seen_millis: now,
        },
    );
    if !inserted {
        return rpc_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            request_id.cloned(),
            -32603,
            "session store unavailable",
        );
    }
    state.receipt(
        Some(&auth.subject),
        Some(&session_id),
        request_id,
        "initialize",
        "allowed",
    );
    let mut response = json_response(
        StatusCode::OK,
        json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {
                "protocolVersion": negotiated,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": server_info(),
            },
        }),
    );
    if let Ok(value) = session_id.parse() {
        response.headers_mut().insert(SESSION_HEADER, value);
    }
    response
}

async fn handle_tool_call(
    state: &McpRemoteState,
    auth: &Authenticated,
    session_id: &str,
    request_id: Option<Value>,
    params: &Value,
) -> Response {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let call = HostedToolCall {
        source_hrn: state.config.source_hrn.canonical(),
        name: name.clone(),
        arguments,
    };
    let initial_authenticator = if auth.initial {
        let Ok(subject) = PrincipalId::new(auth.subject.clone()) else {
            state.receipt(
                Some(&auth.subject),
                Some(session_id),
                request_id.as_ref(),
                "tools/call",
                "unauthenticated",
            );
            return rpc_error(
                StatusCode::UNAUTHORIZED,
                request_id,
                -32001,
                "unauthenticated",
            );
        };
        let Ok(account) = AccountId::new(auth.account.clone()) else {
            state.receipt(
                Some(&auth.subject),
                Some(session_id),
                request_id.as_ref(),
                "tools/call",
                "unauthenticated",
            );
            return rpc_error(
                StatusCode::UNAUTHORIZED,
                request_id,
                -32001,
                "unauthenticated",
            );
        };
        Some(RequestClaimsAuthenticator {
            token_digest: auth.token_digest.clone(),
            claims: PrincipalClaims::new(subject, account),
        })
    } else {
        None
    };
    let authenticator: &dyn PrincipalAuthenticator = match &initial_authenticator {
        Some(authenticator) => authenticator,
        None => state.config.authenticator.as_ref(),
    };
    let outcome = call_hosted_tool(
        authenticator,
        &Credentials::bearer(&auth.raw_token),
        state.config.hosted.as_ref(),
        call,
    )
    .await;
    // A cancellation marker is consumed by the completion of
    // its tool call in every outcome branch, so the same
    // request id reused later in this session is never
    // cancelled by a stale marker. Consumption is scoped to
    // this session: another session's marker for the same
    // request id is untouched.
    let cancelled_key = request_id
        .as_ref()
        .map_or_else(|| "-".into(), Value::to_string);
    match outcome {
        Ok(value) => {
            // A cancellation recorded for this request id before
            // completion is honored in the receipt: the client
            // asked to drop the result, and the audit trail says
            // so explicitly instead of reporting plain success.
            let cancelled = state.take_cancellation(session_id, &cancelled_key);
            state.receipt(
                Some(&auth.subject),
                Some(session_id),
                request_id.as_ref(),
                "tools/call",
                if cancelled { "cancelled" } else { "allowed" },
            );
            json_response(
                StatusCode::OK,
                json!({"jsonrpc": "2.0", "id": request_id, "result": tool_result(value)}),
            )
        }
        Err(HostedToolError::Unauthenticated) => {
            let _ = state.take_cancellation(session_id, &cancelled_key);
            state.receipt(
                Some(&auth.subject),
                Some(session_id),
                request_id.as_ref(),
                "tools/call",
                "unauthenticated",
            );
            rpc_error(
                StatusCode::UNAUTHORIZED,
                request_id,
                -32001,
                "unauthenticated",
            )
        }
        Err(HostedToolError::InvalidArguments(message)) => {
            let _ = state.take_cancellation(session_id, &cancelled_key);
            state.receipt(
                Some(&auth.subject),
                Some(session_id),
                request_id.as_ref(),
                "tools/call",
                "invalid_arguments",
            );
            let message = if message.is_empty() {
                "invalid tool arguments".to_string()
            } else {
                message
            };
            rpc_error(StatusCode::OK, request_id, -32602, &message)
        }
        Err(HostedToolError::StaleCursor(message)) => {
            // Distinguishable from invalid arguments: a tool-level
            // stale-cursor result the client answers by restarting
            // pagination, never by fixing its arguments.
            let _ = state.take_cancellation(session_id, &cancelled_key);
            state.receipt(
                Some(&auth.subject),
                Some(session_id),
                request_id.as_ref(),
                "tools/call",
                "stale_cursor",
            );
            let message = if message.is_empty() {
                crate::query_core::QueryError::stale_cursor()
                    .message()
                    .to_string()
            } else {
                message
            };
            json_response(
                StatusCode::OK,
                json!({
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": tool_error_result(message),
                }),
            )
        }
        Err(error) => {
            let _ = state.take_cancellation(session_id, &cancelled_key);
            state.receipt(
                Some(&auth.subject),
                Some(session_id),
                request_id.as_ref(),
                "tools/call",
                "tool_error",
            );
            json_response(
                StatusCode::OK,
                json!({
                    "jsonrpc": "2.0",
                    "id": request_id,
                    "result": tool_error_result(error.to_string()),
                }),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiation_echoes_supported_and_falls_back_to_latest() {
        assert_eq!(negotiate_version(Some("2025-03-26")), "2025-03-26");
        assert_eq!(negotiate_version(Some("2025-06-18")), "2025-06-18");
        assert_eq!(negotiate_version(Some("1999-01-01")), "2025-06-18");
        assert_eq!(negotiate_version(None), "2025-06-18");
    }

    #[test]
    fn loopback_hosts_are_recognized() {
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("::1"));
        assert!(!is_loopback_host("evil.example"));
        assert!(!is_loopback_host("192.168.1.20"));
    }

    /// Fake clock advanced by hand: TTL and eviction tests run
    /// with no real waits.
    struct FakeClock {
        now: AtomicU64,
    }

    impl FakeClock {
        fn new(start: u64) -> Self {
            Self {
                now: AtomicU64::new(start),
            }
        }

        fn advance(&self, millis: u64) {
            self.now.fetch_add(millis, Ordering::SeqCst);
        }
    }

    impl McpClock for FakeClock {
        fn now_millis(&self) -> u64 {
            self.now.load(Ordering::SeqCst)
        }
    }

    fn test_session(created: u64, last_seen: u64) -> Session {
        Session {
            subject: "alice".to_string(),
            account: "acme".to_string(),
            project_id: "proj-main".to_string(),
            token_digest: "digest-alice".to_string(),
            protocol_version: "2025-06-18".to_string(),
            initialized: false,
            cancelled: VecDeque::new(),
            created_millis: created,
            last_seen_millis: last_seen,
        }
    }

    #[test]
    fn fake_clock_drives_expiry_boundary() {
        let clock = FakeClock::new(10_000);
        let ttl = 1_000u64;
        let mut session = test_session(10_000, 10_000);
        assert_eq!(clock.now_millis(), 10_000);
        assert!(!session.is_expired(clock.now_millis(), ttl));
        clock.advance(999);
        assert!(!session.is_expired(clock.now_millis(), ttl));
        clock.advance(1);
        assert!(
            session.is_expired(clock.now_millis(), ttl),
            "expiry is inclusive at last_seen + ttl"
        );
        // A refreshed last_seen (successful request) restarts
        // the idle window without touching created_millis.
        session.last_seen_millis = clock.now_millis();
        assert!(!session.is_expired(clock.now_millis(), ttl));
    }

    #[test]
    fn purge_expired_keeps_only_live_sessions() {
        let mut sessions: HashMap<String, Session> = HashMap::new();
        sessions.insert("old".to_string(), test_session(0, 0));
        sessions.insert("live".to_string(), test_session(900, 900));
        let removed = purge_expired_sessions(&mut sessions, 1_000, 500);
        assert_eq!(removed, 1);
        assert!(sessions.contains_key("live"));
        assert!(!sessions.contains_key("old"));
        assert_eq!(purge_expired_sessions(&mut sessions, 1_000, 500), 0);
    }

    #[test]
    fn evict_oldest_idle_prefers_least_recently_seen() {
        let mut sessions: HashMap<String, Session> = HashMap::new();
        sessions.insert("a".to_string(), test_session(0, 100));
        sessions.insert("b".to_string(), test_session(0, 50));
        sessions.insert("c".to_string(), test_session(0, 50));
        // Tie on last_seen: created equal, session id breaks it
        // deterministically ("b" before "c").
        assert!(evict_oldest_idle(&mut sessions, |_| true));
        assert!(!sessions.contains_key("b"));
        assert!(evict_oldest_idle(&mut sessions, |s| s.subject == "alice"));
        assert!(!sessions.contains_key("c"));
        assert!(!evict_oldest_idle(&mut sessions, |s| s.subject == "eve"));
        assert!(sessions.contains_key("a"));
    }

    #[test]
    fn cancellations_are_bounded_idempotent_and_consumed() {
        let mut session = test_session(0, 0);
        session.record_cancellation("1".to_string(), 3);
        session.record_cancellation("1".to_string(), 3);
        assert_eq!(session.cancelled.len(), 1, "repeat must be idempotent");
        session.record_cancellation("2".to_string(), 3);
        session.record_cancellation("3".to_string(), 3);
        session.record_cancellation("4".to_string(), 3);
        assert_eq!(
            session.cancelled.iter().collect::<Vec<_>>(),
            vec!["2", "3", "4"],
            "oldest marker evicted FIFO beyond the bound"
        );
        assert!(!session.take_cancellation("1"));
        assert!(session.take_cancellation("3"));
        assert!(!session.take_cancellation("3"), "consumed once only");
    }

    #[test]
    fn receipt_log_evicts_oldest_and_counts_dropped() {
        let mut log = ReceiptLog::default();
        for seq in 0..7u64 {
            log.push(Arc::from(format!("{{\"seq\": {seq}}}")), 3);
        }
        assert_eq!(log.appended, 7);
        assert_eq!(log.dropped, 4);
        assert_eq!(log.entries.len(), 3);
        assert_eq!(log.oldest_seq(), 4);
    }

    #[test]
    fn receipt_log_pages_respect_entry_and_byte_caps() {
        let mut log = ReceiptLog::default();
        for seq in 0..5u64 {
            // 12 serialized bytes each.
            log.push(Arc::from(format!("{{\"seq\": {seq:02}}}")), 10);
        }
        let (page, next) = log.page_raw(0, 2, usize::MAX);
        assert_eq!(page.entries.len(), 2);
        assert!(!page.truncated);
        assert_eq!(next, 2);
        let (page, next) = log.page_raw(next, 10, 30);
        assert_eq!(
            page.entries.len(),
            2,
            "30 bytes fit two 12-byte entries, not three"
        );
        assert_eq!(next, 4);
        let (page, next) = log.page_raw(next, 10, 30);
        assert_eq!(page.entries.len(), 1);
        assert_eq!(next, 5);
        let (page, next) = log.page_raw(next, 10, 30);
        assert!(page.entries.is_empty());
        assert_eq!(next, 5, "cursor at the end is preserved");
    }

    #[test]
    fn receipt_log_page_flags_truncation_and_oversized_first_entry() {
        let mut log = ReceiptLog::default();
        for _ in 0..4 {
            log.push(Arc::from("x".repeat(20)), 2);
        }
        let (page, next) = log.page_raw(0, 10, 10);
        assert!(page.truncated, "cursor 0 points at evicted entries");
        assert_eq!(
            page.entries.len(),
            1,
            "oversized first entry still progresses"
        );
        assert!(page.oversized_entry);
        assert_eq!(next, 3);
        let (page, next) = log.page_raw(99, 10, 10);
        assert!(page.entries.is_empty());
        assert!(!page.truncated);
        assert_eq!(next, 99, "future cursor preserved, never rewound");
    }

    #[test]
    fn serialized_receipt_is_capped_with_truncation_marker() {
        let huge = "r".repeat(MAX_RECEIPT_BYTES * 2);
        let capped = serialize_receipt_capped(json!({
            "surface": "mcp-remote",
            "subject": "alice",
            "sessionId": "s1",
            "requestId": huge,
            "method": "ping",
            "outcome": "allowed",
        }));
        assert!(capped.len() <= MAX_RECEIPT_BYTES);
        let parsed: Value = serde_json::from_str(&capped).expect("valid json");
        assert_eq!(parsed["requestId"], "<truncated>");
        assert_eq!(parsed["outcome"], "allowed");
        let normal = serialize_receipt_capped(json!({"requestId": 7}));
        assert_eq!(
            normal, r#"{"requestId":7}"#,
            "small entries pass through verbatim"
        );
    }

    #[test]
    fn default_limits_are_bounded_and_normalized() {
        let limits = McpRemoteLimits::default().normalized();
        assert_eq!(limits.session_ttl, Duration::from_secs(30 * 60));
        assert_eq!(limits.max_receipts, MAX_RETAINED_RECEIPTS);
        assert!(limits.receipts_page_max_bytes >= MAX_RECEIPT_BYTES);
        let zeroed = McpRemoteLimits {
            session_ttl: Duration::ZERO,
            max_sessions: 0,
            max_sessions_per_credential: 0,
            max_cancelled_per_session: 0,
            max_receipts: 0,
            receipts_page_max_entries: 0,
            receipts_page_max_bytes: 0,
        }
        .normalized();
        assert!(zeroed.max_sessions >= 1 && zeroed.max_receipts >= 1);
        assert!(!zeroed.session_ttl.is_zero());
    }

    #[test]
    fn absurd_limits_are_clamped_to_the_documented_ceilings() {
        let absurd = McpRemoteLimits {
            session_ttl: Duration::MAX,
            max_sessions: usize::MAX,
            max_sessions_per_credential: usize::MAX,
            max_cancelled_per_session: usize::MAX,
            max_receipts: usize::MAX,
            receipts_page_max_entries: usize::MAX,
            receipts_page_max_bytes: usize::MAX,
        }
        .normalized();
        assert_eq!(absurd.session_ttl, MAX_SESSION_TTL);
        assert_eq!(absurd.max_sessions, MAX_SESSIONS);
        assert_eq!(
            absurd.max_sessions_per_credential,
            MAX_SESSIONS_PER_CREDENTIAL
        );
        assert_eq!(absurd.max_cancelled_per_session, MAX_CANCELLED_PER_SESSION);
        assert_eq!(absurd.max_receipts, MAX_RECEIPTS_LIMIT);
        assert_eq!(absurd.receipts_page_max_entries, MAX_RECEIPTS_PAGE_ENTRIES);
        assert_eq!(absurd.receipts_page_max_bytes, MAX_RECEIPTS_PAGE_BYTES);
        // Values at or below each ceiling pass through unchanged.
        let at_ceiling = McpRemoteLimits {
            session_ttl: MAX_SESSION_TTL,
            max_sessions: MAX_SESSIONS,
            max_sessions_per_credential: MAX_SESSIONS_PER_CREDENTIAL,
            max_cancelled_per_session: MAX_CANCELLED_PER_SESSION,
            max_receipts: MAX_RECEIPTS_LIMIT,
            receipts_page_max_entries: MAX_RECEIPTS_PAGE_ENTRIES,
            receipts_page_max_bytes: MAX_RECEIPTS_PAGE_BYTES,
        }
        .normalized();
        assert_eq!(at_ceiling, absurd);
        let defaults = McpRemoteLimits::default().normalized();
        assert!(defaults.max_sessions <= MAX_SESSIONS);
        assert!(defaults.max_receipts <= MAX_RECEIPTS_LIMIT);
        assert!(defaults.session_ttl <= MAX_SESSION_TTL);
    }

    #[test]
    fn oversized_cancellation_keys_are_digest_bounded_and_match_on_take() {
        let mut session = test_session(0, 0);
        let huge = "x".repeat(8_192);
        let other_huge = format!("{}y", "x".repeat(8_191));
        session.record_cancellation(huge.clone(), MAX_CANCELLED_PER_SESSION);
        session.record_cancellation(huge.clone(), MAX_CANCELLED_PER_SESSION);
        assert_eq!(
            session.cancelled.len(),
            1,
            "repeat oversized cancellation must be idempotent"
        );
        let stored = &session.cancelled[0];
        assert!(stored.len() <= MAX_RECEIPT_BYTES, "entry byte bound");
        assert_eq!(stored.len(), 71, "oversized marker collapses to a digest");
        assert!(stored.starts_with("sha256:"), "stored: {stored}");
        assert!(
            !huge.starts_with(stored.as_str()),
            "the verbatim oversized id must not be retained"
        );
        assert!(
            !session.take_cancellation(&other_huge),
            "a distinct oversized id must not match the digest marker"
        );
        assert!(
            session.take_cancellation(&huge),
            "the oversized id must match its own digest marker"
        );
        assert!(!session.take_cancellation(&huge), "consumed once only");

        // Many oversized markers: every retained entry stays
        // within the per-entry byte cap.
        for i in 0..10u64 {
            session.record_cancellation(
                format!("{}-{i}", "z".repeat(8_192)),
                MAX_CANCELLED_PER_SESSION,
            );
        }
        assert!(
            session
                .cancelled
                .iter()
                .all(|entry| entry.len() <= MAX_RECEIPT_BYTES),
            "every retained marker must respect the byte cap"
        );
    }
}
