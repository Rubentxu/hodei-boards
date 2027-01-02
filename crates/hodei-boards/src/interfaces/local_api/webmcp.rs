//! WebMCP bridge over the served browser API (HDB-288).
//!
//! The served GUI shim (`/webmcp-shim.js`) feature-detects
//! `navigator.modelContext` and registers tools only when the browser
//! supports WebMCP; without support it is a silent no-op and the usual
//! GUI and keyboard paths are untouched. This module is the server
//! side of that bridge:
//!
//! - Same web principal: every route rides the parent router's guards
//!   (Host/Origin plus, in the hosted profile, the per-request Bearer
//!   authentication and Cedar decision), so a tool call is authorized
//!   exactly like the equivalent GUI call. No second authorization
//!   channel and no credential is ever embedded in the served page:
//!   the short-lived tool-session token is issued over an authenticated
//!   request at runtime and only its digest is kept server-side.
//! - Explicit consent per mutation: `create_task` and
//!   `update_task_status` require a single-use consent permit bound to
//!   (session, tool, arguments digest). Without a permit the execute
//!   route writes nothing and answers a visible error. Read-only
//!   `search_tasks` needs no consent.
//! - Immediate invalidation (AC2): sessions and permits are bound to
//!   a generation counter plus the scope key of the served project.
//!   Switching scope (`POST /api/work/scope`), initializing a project
//!   and adopting an externally created project bump the generation
//!   and drop every session and permit; closing the tool session
//!   (`POST /api/webmcp/session/revoke`, the logout hook for the shim)
//!   drops that session. A call presenting a pre-change token or
//!   permit after the change fails closed.
//! - Read-back (AC1): every mutation response re-reads the affected
//!   record from the corpus and reports the verification verdict via
//!   the shared capability helpers (HDB-231); an unconfirmed status
//!   change is a visible conflict, never a reported success.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Extension, State};
use axum::http::StatusCode;
use axum::response::Response;
use hodei_authz::VerifiedContext;
use hodei_boards_backlog::mutate::{CreateTaskInput, EditTaskInput};
use hodei_boards_backlog::task;
use serde_json::{json, Value};

use super::{
    error_response, json_response, mutation_response, parse_json_or_internal_error, sha256_hex,
    LocalApiState, TaskJsonOptions,
};

/// Lifetime of an issued tool session.
const SESSION_TTL: Duration = Duration::from_secs(15 * 60);
/// Lifetime of a single-use consent permit.
const CONSENT_TTL: Duration = Duration::from_secs(2 * 60);
/// Tools that mutate the corpus and therefore require consent.
const MUTATING_TOOLS: [&str; 2] = ["create_task", "update_task_status"];

/// One issued tool session. Only the digest of the presented token is
/// stored, so a state dump never yields a usable credential.
#[derive(Debug)]
struct SessionBinding {
    principal: String,
    scope_key: String,
    generation: u64,
    expires_at: Instant,
}

/// One unused consent decision for exactly one (tool, arguments) pair.
#[derive(Debug)]
struct ConsentPermit {
    session_digest: String,
    tool: String,
    args_digest: String,
    generation: u64,
    expires_at: Instant,
    consumed: bool,
}

/// Server-side WebMCP session and consent registry (HDB-288).
#[derive(Debug)]
pub struct WebMcpSessions {
    generation: AtomicU64,
    sessions: Mutex<HashMap<String, SessionBinding>>,
    permits: Mutex<HashMap<String, ConsentPermit>>,
}

impl Default for WebMcpSessions {
    fn default() -> Self {
        Self::new()
    }
}

/// Why a presented session token or consent permit was refused. The
/// `code` strings are the stable wire contract the shim surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    UnknownSession,
    StaleGeneration,
    ScopeMismatch,
    PrincipalMismatch,
    Expired,
    ConsentRequired,
    ConsentMismatch,
    ConsentConsumed,
}

impl Refusal {
    fn code(self) -> &'static str {
        match self {
            Self::UnknownSession => "webmcp-session-unknown",
            Self::StaleGeneration => "webmcp-session-stale",
            Self::ScopeMismatch => "webmcp-scope-mismatch",
            Self::PrincipalMismatch => "webmcp-principal-mismatch",
            Self::Expired => "webmcp-session-expired",
            Self::ConsentRequired => "webmcp-consent-required",
            Self::ConsentMismatch => "webmcp-consent-mismatch",
            Self::ConsentConsumed => "webmcp-consent-consumed",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::UnknownSession => {
                "WebMCP tool session is unknown; it may have been revoked or invalidated"
            }
            Self::StaleGeneration => {
                "WebMCP tool session is stale: the project or session changed after it was issued"
            }
            Self::ScopeMismatch => "WebMCP tool session belongs to a different project scope",
            Self::PrincipalMismatch => "WebMCP tool session belongs to a different principal",
            Self::Expired => "WebMCP tool session or consent has expired",
            Self::ConsentRequired => "WebMCP mutations require explicit user consent first",
            Self::ConsentMismatch => "WebMCP consent does not cover this tool call",
            Self::ConsentConsumed => "WebMCP consent was already used",
        }
    }
}

impl WebMcpSessions {
    /// A fresh registry at generation 1 with no sessions.
    #[must_use]
    pub fn new() -> Self {
        Self {
            generation: AtomicU64::new(1),
            sessions: Mutex::new(HashMap::new()),
            permits: Mutex::new(HashMap::new()),
        }
    }

    /// Current generation; every invalidation bumps it.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    /// Invalidates every session and permit immediately (AC2): the
    /// generation moves and all bindings are dropped, so any call
    /// still presenting a pre-change token fails closed.
    pub fn invalidate_all(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.sessions.lock().expect("webmcp sessions lock").clear();
        self.permits.lock().expect("webmcp permits lock").clear();
    }

    /// Issues a tool session for one principal in one scope. Returns
    /// the raw token exactly once; only its digest is retained.
    fn issue(&self, principal: &str, scope_key: &str) -> String {
        self.prune();
        let token = random_token_hex();
        let digest = sha256_hex(token.as_bytes());
        self.sessions.lock().expect("webmcp sessions lock").insert(
            digest,
            SessionBinding {
                principal: principal.to_string(),
                scope_key: scope_key.to_string(),
                generation: self.generation(),
                expires_at: Instant::now() + SESSION_TTL,
            },
        );
        token
    }

    /// Validates a presented token against the live principal, scope
    /// and generation. Returns the session digest on success.
    fn validate(&self, token: &str, principal: &str, scope_key: &str) -> Result<String, Refusal> {
        if token.trim().is_empty() {
            return Err(Refusal::UnknownSession);
        }
        let digest = sha256_hex(token.as_bytes());
        let sessions = self.sessions.lock().expect("webmcp sessions lock");
        let Some(binding) = sessions.get(&digest) else {
            return Err(Refusal::UnknownSession);
        };
        if binding.expires_at <= Instant::now() {
            return Err(Refusal::Expired);
        }
        if binding.generation != self.generation() {
            return Err(Refusal::StaleGeneration);
        }
        if binding.scope_key != scope_key {
            return Err(Refusal::ScopeMismatch);
        }
        if binding.principal != principal {
            return Err(Refusal::PrincipalMismatch);
        }
        Ok(digest)
    }

    /// Drops one session and every permit issued under it (logout).
    fn revoke(&self, token: &str) {
        let digest = sha256_hex(token.as_bytes());
        self.sessions
            .lock()
            .expect("webmcp sessions lock")
            .remove(&digest);
        self.permits
            .lock()
            .expect("webmcp permits lock")
            .retain(|_, permit| permit.session_digest != digest);
    }

    /// Records one explicit consent decision as a single-use permit
    /// bound to the exact (tool, arguments) pair it covers.
    fn grant_consent(&self, session_digest: &str, tool: &str, args_digest: &str) -> String {
        self.prune();
        let permit_id = random_token_hex();
        let key = sha256_hex(permit_id.as_bytes());
        self.permits.lock().expect("webmcp permits lock").insert(
            key,
            ConsentPermit {
                session_digest: session_digest.to_string(),
                tool: tool.to_string(),
                args_digest: args_digest.to_string(),
                generation: self.generation(),
                expires_at: Instant::now() + CONSENT_TTL,
                consumed: false,
            },
        );
        permit_id
    }

    /// Consumes the permit presented with an execute call. A permit
    /// is spent by the attempt that presents it validly, so a failed
    /// domain write can never be replayed under the same consent.
    fn consume_consent(
        &self,
        permit_id: &str,
        session_digest: &str,
        tool: &str,
        args_digest: &str,
    ) -> Result<(), Refusal> {
        if permit_id.trim().is_empty() {
            return Err(Refusal::ConsentRequired);
        }
        let key = sha256_hex(permit_id.as_bytes());
        let mut permits = self.permits.lock().expect("webmcp permits lock");
        let Some(permit) = permits.get_mut(&key) else {
            return Err(Refusal::ConsentRequired);
        };
        if permit.expires_at <= Instant::now() {
            return Err(Refusal::Expired);
        }
        if permit.generation != self.generation() {
            return Err(Refusal::StaleGeneration);
        }
        if permit.consumed {
            return Err(Refusal::ConsentConsumed);
        }
        if permit.session_digest != session_digest
            || permit.tool != tool
            || permit.args_digest != args_digest
        {
            return Err(Refusal::ConsentMismatch);
        }
        permit.consumed = true;
        Ok(())
    }

    /// Drops expired sessions and permits so the registry stays
    /// bounded by live authorizations only.
    fn prune(&self) {
        let now = Instant::now();
        self.sessions
            .lock()
            .expect("webmcp sessions lock")
            .retain(|_, binding| binding.expires_at > now);
        self.permits
            .lock()
            .expect("webmcp permits lock")
            .retain(|_, permit| permit.expires_at > now);
    }
}

/// 32 random bytes as lowercase hex, from the OS entropy source. The
/// token never leaves the issuing response, so it cannot leak in the
/// served page; only its SHA-256 digest is retained.
fn random_token_hex() -> String {
    use std::io::Read as _;
    let mut bytes = [0u8; 32];
    // Read exactly 32 bytes: `/dev/urandom` never signals EOF, so a
    // read-to-end would grow without bound instead of filling.
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_ok();
    if !filled {
        // Fallback entropy when /dev/urandom is unavailable: mix time,
        // pid and a process-wide counter through SHA-256.
        static FALLBACK_COUNTER: AtomicU64 = AtomicU64::new(0);
        let counter = FALLBACK_COUNTER.fetch_add(1, Ordering::SeqCst);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let material = format!("{}:{}:{counter}", std::process::id(), nanos);
        let digest = sha256_hex(material.as_bytes());
        return digest;
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Digest covering one exact tool call: a consent permit granted for
/// other arguments never authorizes different arguments.
#[must_use]
pub fn args_digest(tool: &str, arguments: &Value) -> String {
    sha256_hex(json!([tool, arguments]).to_string().as_bytes())
}

/// Tool descriptors announced to a WebMCP-capable browser. The names
/// and schemas mirror the bundle adapter (HDB-59); the execution path
/// differs: mutations run through this bridge with consent.
#[must_use]
pub fn tool_descriptors() -> Vec<Value> {
    vec![
        json!({
            "name": "create_task",
            "description": "Create a task in the current project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "description": { "type": "string" },
                    "status": { "type": "string" },
                    "assignee": { "type": "array", "items": { "type": "string" } },
                    "labels": { "type": "array", "items": { "type": "string" } },
                    "intentKey": { "type": "string", "description": "Optional client-generated key for this one creation attempt (HDB-346). Reusing it with the same body returns the originally created task instead of duplicating it; reusing it with a different body conflicts. A damaged, incompletely recorded intent also conflicts without creating anything, with the distinct CREATE_INTENT_INCOMPLETE code. Mint a fresh key for a deliberate new creation." }
                },
                "required": ["title"]
            },
            "mutating": true,
            "consentRequired": true,
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false}
        }),
        json!({
            "name": "search_tasks",
            "description": "Search tasks in the current project.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "limit": { "type": "number" }
                },
                "required": ["query"]
            },
            "mutating": false,
            "consentRequired": false,
            "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true}
        }),
        json!({
            "name": "board_cards",
            "description": "Read one cursor page of board cards in the current project through the shared query core (HDB-362); same ID sequence and nextCursor as GET /api/board/cards for the same query and snapshot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "statusId": { "type": "string" },
                    "limit": { "type": "number" },
                    "after": { "type": "string" }
                }
            },
            "mutating": false,
            "consentRequired": false,
            "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true}
        }),
        json!({
            "name": "history_tasks",
            "description": "Read one cursor page of finished work in the current project through the shared query core (HDB-362); same ID sequence and nextCursor as GET /api/history/tasks for the same query and snapshot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "scope": { "type": "string" },
                    "from": { "type": "string" },
                    "until": { "type": "string" },
                    "q": { "type": "string" },
                    "assignee": { "type": "string" },
                    "tag": { "type": "string" },
                    "milestone": { "type": "string" },
                    "unknownDate": { "type": "boolean" },
                    "tzOffsetMinutes": { "type": "number" },
                    "limit": { "type": "number" },
                    "after": { "type": "string" }
                }
            },
            "mutating": false,
            "consentRequired": false,
            "annotations": {"readOnlyHint": true, "destructiveHint": false, "idempotentHint": true}
        }),
        json!({
            "name": "update_task_status",
            "description": "Change the status of a task by id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "status": { "type": "string" }
                },
                "required": ["id", "status"]
            },
            "mutating": true,
            "consentRequired": true,
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "idempotentHint": false}
        }),
    ]
}

/// Whether a tool name mutates the corpus and needs consent.
#[must_use]
pub fn tool_is_mutating(tool: &str) -> bool {
    MUTATING_TOOLS.contains(&tool)
}

/// Principal the tool session binds to: the verified browser-session
/// subject in the hosted profile, the single local user otherwise.
fn webmcp_principal(state: &LocalApiState, context: &Option<Extension<VerifiedContext>>) -> String {
    if state.hosted.is_some() {
        return LocalApiState::hosted_context(context)
            .map(|ctx| ctx.principal().subject().as_str().to_string())
            .unwrap_or_default();
    }
    "local-single-user".to_string()
}

/// Refusal answer with the stable wire code and the live generation,
/// so the shim can tell a stale session from a transient failure.
fn refusal_response(state: &LocalApiState, refusal: Refusal) -> Response {
    json_response(
        StatusCode::CONFLICT,
        json!({
            "error": refusal.message(),
            "code": refusal.code(),
            "generation": state.webmcp.generation(),
        }),
    )
}

/// Lists the tool descriptors. Registration stays client-side behind
/// the shim's feature detection; this route only publishes what the
/// bridge can execute, to an already-authenticated caller.
pub async fn get_webmcp_tools() -> Response {
    json_response(
        StatusCode::OK,
        json!({
            "tools": tool_descriptors(),
            "consentRequiredForMutations": true,
        }),
    )
}

/// Issues a tool session bound to the caller's principal and the
/// currently served project scope. The parent guard has already
/// authenticated and authorized this same-origin request, so the
/// session inherits the web principal instead of minting a new one.
pub async fn post_webmcp_session(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
) -> Response {
    let principal = webmcp_principal(&state, &context);
    if principal.is_empty() {
        return error_response(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let scope_key = state.read_scope_key();
    let token = state.webmcp.issue(&principal, &scope_key);
    json_response(
        StatusCode::OK,
        json!({
            "sessionToken": token,
            "generation": state.webmcp.generation(),
            "principal": principal,
            "expiresInSeconds": SESSION_TTL.as_secs(),
            "tools": tool_descriptors()
                .iter()
                .filter_map(|tool| tool.get("name").and_then(Value::as_str).map(str::to_string))
                .collect::<Vec<_>>(),
        }),
    )
}

/// Closes one tool session and its permits (the shim's logout hook).
/// Idempotent: revoking an unknown token still answers success, so a
/// pagehide beacon can never surface an error path.
pub async fn post_webmcp_session_revoke(
    State(state): State<LocalApiState>,
    body: Bytes,
) -> Response {
    let payload = parse_json_or_internal_error(&body).unwrap_or_else(|_| json!({}));
    if let Some(token) = payload.get("sessionToken").and_then(Value::as_str) {
        state.webmcp.revoke(token);
    }
    json_response(StatusCode::OK, json!({ "revoked": true }))
}

/// Records the user's explicit consent for one exact mutation call.
/// Nothing is written here; the permit only authorizes the matching
/// execute call, once. Anything other than an explicit boolean
/// `consented: true` (missing, non-boolean or `false`) answers 403
/// and grants nothing.
pub async fn post_webmcp_consent(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_or_internal_error(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(object) = payload.as_object() else {
        return error_response(StatusCode::BAD_REQUEST, "consent body must be an object");
    };
    let token = object
        .get("sessionToken")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let principal = webmcp_principal(&state, &context);
    let scope_key = state.read_scope_key();
    let session_digest = match state.webmcp.validate(token, &principal, &scope_key) {
        Ok(digest) => digest,
        Err(refusal) => return refusal_response(&state, refusal),
    };
    let tool = object
        .get("tool")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !tool_is_mutating(tool) {
        return error_response(StatusCode::BAD_REQUEST, "tool does not require consent");
    }
    // Consent is strict: only an explicit boolean `true` grants a
    // permit. A missing field, a non-boolean value or `false` all
    // deny without writing (an absent field must never default to
    // consent).
    if object.get("consented").and_then(Value::as_bool) != Some(true) {
        state.hosted_audit(&context, "webmcp.consent", "denied");
        return json_response(
            StatusCode::FORBIDDEN,
            json!({
                "error": "User consent was refused; nothing was written",
                "code": "webmcp-consent-denied",
            }),
        );
    }
    let arguments = object.get("arguments").cloned().unwrap_or(Value::Null);
    let digest = args_digest(tool, &arguments);
    let permit = state.webmcp.grant_consent(&session_digest, tool, &digest);
    json_response(
        StatusCode::OK,
        json!({
            "consentId": permit,
            "tool": tool,
            "expiresInSeconds": CONSENT_TTL.as_secs(),
        }),
    )
}

/// Executes one tool call through the same domain core and gate
/// checks as the GUI routes. Mutations additionally require the
/// matching single-use consent permit; the result re-reads the
/// affected record so the caller confirms the effect, not the echo.
pub async fn post_webmcp_execute(
    State(state): State<LocalApiState>,
    context: Option<Extension<VerifiedContext>>,
    body: Bytes,
) -> Response {
    let payload = match parse_json_or_internal_error(&body) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(object) = payload.as_object() else {
        return error_response(StatusCode::BAD_REQUEST, "execute body must be an object");
    };
    let token = object
        .get("sessionToken")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let principal = webmcp_principal(&state, &context);
    let scope_key = state.read_scope_key();
    let session_digest = match state.webmcp.validate(token, &principal, &scope_key) {
        Ok(digest) => digest,
        Err(refusal) => return refusal_response(&state, refusal),
    };
    let tool = object
        .get("tool")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let arguments = object.get("arguments").cloned().unwrap_or(Value::Null);
    if tool_is_mutating(tool) {
        // Same web principal, same door: the guard admits every
        // WebMCP route under the source read decision (so a
        // read-only principal may still use `search_tasks`), and a
        // mutation additionally needs the source write decision the
        // equivalent GUI collection route requires. The permit is
        // not consumed by a denied attempt.
        if state.hosted_is_gated() {
            let allowed = LocalApiState::hosted_context(&context)
                .and_then(|ctx| state.hosted.as_ref().map(|gate| (gate, ctx)))
                .is_some_and(|(gate, ctx)| gate.can_write_source(ctx));
            if !allowed {
                state.hosted_audit(&context, "webmcp.execute", "denied");
                return error_response(StatusCode::FORBIDDEN, "Forbidden");
            }
        }
        let consent_id = object
            .get("consentId")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let digest = args_digest(tool, &arguments);
        if let Err(refusal) =
            state
                .webmcp
                .consume_consent(consent_id, &session_digest, tool, &digest)
        {
            state.hosted_audit(&context, "webmcp.execute", refusal.code());
            return refusal_response(&state, refusal);
        }
    }
    match tool {
        "create_task" => execute_create_task(&state, &context, &arguments).await,
        "update_task_status" => execute_update_task_status(&state, &context, &arguments).await,
        "search_tasks" => execute_search_tasks(&state, &context, &arguments).await,
        "board_cards" => execute_board_cards(&state, &context, &arguments).await,
        "history_tasks" => execute_history_tasks(&state, &context, &arguments).await,
        _ => error_response(StatusCode::BAD_REQUEST, "unknown WebMCP tool"),
    }
}

/// Required non-empty string argument, with the bundle adapter's
/// error wording so tool callers see one consistent contract.
fn required_string(arguments: &Value, field: &str) -> Result<String, Response> {
    arguments
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            error_response(
                StatusCode::BAD_REQUEST,
                &format!("Tool input requires a non-empty \"{field}\" string."),
            )
        })
}

/// Optional string-list argument; non-string entries are dropped the
/// way the bundle adapter filters them.
fn string_list(arguments: &Value, field: &str) -> Vec<String> {
    arguments
        .get(field)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

async fn execute_create_task(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    arguments: &Value,
) -> Response {
    let title = match required_string(arguments, "title") {
        Ok(title) => title,
        Err(response) => return response,
    };
    // Same blank-title guard the capability contract publishes
    // (HDB-231): validate before any write request touches the lock.
    if let Err(message) = crate::capabilities::validate_webmcp_create_title(&title) {
        return error_response(StatusCode::BAD_REQUEST, message);
    }
    // Optional create intent (HDB-346): same contract as the GUI
    // route — the caller mints one key per attempt and reuses it
    // only to retry that attempt.
    let intent_key = match arguments.get("intentKey") {
        None | Some(Value::Null) => None,
        Some(Value::String(value)) => Some(value.clone()),
        Some(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Create intent key must be a string.",
            )
        }
    };
    let status = arguments
        .get("status")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("To Do")
        .to_string();
    let input = CreateTaskInput {
        title: title.trim().to_string(),
        description: arguments
            .get("description")
            .and_then(Value::as_str)
            .map(str::to_string),
        status: Some(status),
        assignee: Some(string_list(arguments, "assignee")),
        labels: string_list(arguments, "labels"),
        priority: None,
        task_type: None,
        project: None,
        due_date: None,
        milestone: None,
        parent: None,
        dependencies: Vec::new(),
        references: Vec::new(),
        documentation: Vec::new(),
        modified_files: Vec::new(),
        ordinal: None,
        acceptance_criteria: Vec::new(),
        acceptance_criteria_items: Vec::new(),
        definition_of_done_add: Vec::new(),
        disable_definition_of_done_defaults: false,
        implementation_plan: None,
        implementation_notes: None,
        final_summary: None,
    };
    // Gated store confinement, mirroring the GUI create route: an
    // escaped task store or a planted symlink refuses before a byte
    // is created, under the same audit outcome.
    if state.hosted_is_gated() {
        let project = state.project.read().expect("project lock");
        let planted_file_link = std::fs::read_dir(project.tasks_dir())
            .map(|entries| entries.flatten().any(|entry| entry.path().is_symlink()))
            .unwrap_or(false);
        if !state.hosted_task_store_confined(&project) || planted_file_link {
            state.hosted_audit(context, "webmcp.create_task", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Task not found");
        }
    }
    let visible_ids = if state.hosted_is_gated() {
        let project = state.project.read().expect("project lock");
        state.hosted_visible_task_id_set(context, &task::load_tasks(&project).unwrap_or_default())
    } else {
        None
    };
    let intent = intent_key.map(|key| {
        let actor = webmcp_principal(state, context);
        let actor = if actor.trim().is_empty() {
            "local-single-user".to_string()
        } else {
            actor
        };
        hodei_boards_backlog::mutate::CreateTaskIntent::new(
            key,
            actor,
            hodei_boards_backlog::mutate::TASK_CREATE_INTENT_OPERATION,
        )
    });
    let project = std::sync::Arc::clone(&state.project);
    let outcome = tokio::task::spawn_blocking(move || {
        let guard = project.read().expect("project lock");
        hodei_boards_backlog::mutate::create_task_with_intent(
            &guard,
            input,
            visible_ids.as_ref(),
            &[],
            intent.as_ref(),
        )
    })
    .await;
    match outcome {
        Ok(Ok(created)) => {
            state.request_watch();
            // Read-back (AC1): reload the corpus and confirm the new
            // record carries the requested title before reporting.
            let project = state.project.read().expect("project lock");
            let reread = task::load_tasks(&project)
                .unwrap_or_default()
                .into_iter()
                .find(|task| task.id == created.task.id);
            let Some(reread) = reread else {
                return json_response(
                    StatusCode::CONFLICT,
                    json!({
                        "error": "Created task could not be re-read; effect unconfirmed",
                        "code": "webmcp-unconfirmed",
                        "taskId": created.task.id,
                    }),
                );
            };
            let mut value = super::task_json_with(&reread, TaskJsonOptions::mutation());
            if state.hosted_is_gated() {
                let visible_tasks = state
                    .hosted_visible_tasks(context, task::load_tasks(&project).unwrap_or_default());
                let visible_documents = state.hosted_visible_documents_in(context, &project);
                let prefix = project
                    .config
                    .task_prefix
                    .clone()
                    .unwrap_or_else(|| "task".to_string());
                state.hosted_scrub_task_value(
                    &mut value,
                    &visible_tasks,
                    &visible_documents,
                    &prefix,
                );
            }
            json_response(
                StatusCode::OK,
                json!({
                    "tool": "create_task",
                    "task": value,
                    "verification": {
                        "confirmed": reread.title == created.task.title,
                        "taskId": reread.id,
                        "title": reread.title,
                        "intentReplayed": created.intent_replayed,
                    },
                    "generation": state.webmcp.generation(),
                }),
            )
        }
        Ok(Err(error)) => mutation_response(&error),
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("the task create stopped unexpectedly: {error}"),
        ),
    }
}

async fn execute_update_task_status(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    arguments: &Value,
) -> Response {
    let id = match required_string(arguments, "id") {
        Ok(id) => id,
        Err(response) => return response,
    };
    let requested = match required_string(arguments, "status") {
        Ok(status) => status,
        Err(response) => return response,
    };
    if state.hosted_is_gated() && !state.hosted_can_write_task(context, &id) {
        state.hosted_audit(context, "webmcp.update_task_status", "denied");
        return error_response(StatusCode::BAD_REQUEST, &format!("Task not found: {id}"));
    }
    let project = state.project.read().expect("project lock").clone();
    // Gated store confinement, mirroring `put_task`: refuse before
    // the mutation core loads or writes through an escaped store;
    // the uniform answer matches a missing task.
    if !state.hosted_task_store_confined(&project) {
        state.hosted_audit(context, "webmcp.update_task_status", "traversal_denied");
        return error_response(StatusCode::NOT_FOUND, "Task not found");
    }
    let loaded = task::load_tasks(&project).unwrap_or_default();
    let previous_task = loaded
        .iter()
        .find(|task| task::task_ids_equal(&task.id, &id, "task"));
    // Per-file write confinement (mirror `put_task`): a planted
    // symlink at the target task (or draft) file itself refuses
    // the edit before the core writes through it.
    if state.hosted_is_gated() {
        let target_path = previous_task
            .and_then(|task| task.file_path.as_ref())
            .cloned()
            .or_else(|| {
                hodei_boards_backlog::lifecycle::list_drafts(&project)
                    .into_iter()
                    .find(|draft| task::task_ids_equal(&draft.id, &id, "draft"))
                    .and_then(|draft| draft.file_path)
            });
        if target_path
            .as_ref()
            .is_some_and(|path| !state.hosted_write_confined(&project, path))
        {
            state.hosted_audit(context, "webmcp.update_task_status", "traversal_denied");
            return error_response(StatusCode::NOT_FOUND, "Task not found");
        }
    }
    let previous_status = previous_task.map(|task| task.status.clone());
    let visible_ids = state.hosted_visible_task_id_set(context, &loaded);
    let input = EditTaskInput {
        status: Some(requested.clone()),
        ..EditTaskInput::default()
    };
    let edit_project = project.clone();
    let task_id = id.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        hodei_boards_backlog::mutate::edit_task_with_visible_ids(
            &edit_project,
            &task_id,
            input,
            visible_ids.as_ref(),
        )
    })
    .await;
    match outcome {
        Ok(Ok(_updated)) => {
            state.request_watch();
            // Read-back verdict through the shared HDB-231 helper: a
            // 200 that still shows the old status is unconfirmed,
            // surfaced as a conflict and never auto-retried.
            let reread_tasks = task::load_tasks(&project).unwrap_or_default();
            let reread_status = reread_tasks
                .iter()
                .find(|task| task::task_ids_equal(&task.id, &id, "task"))
                .map(|task| task.status.clone());
            let verification = crate::capabilities::verify_webmcp_status_update(
                &id,
                &requested,
                previous_status.as_deref(),
                200,
                reread_status.as_deref(),
                None,
                None,
            );
            let mut task_value = reread_tasks
                .iter()
                .find(|task| task::task_ids_equal(&task.id, &id, "task"))
                .map(|task| super::task_json_with(task, TaskJsonOptions::mutation()));
            // Same gated scrub as the GUI write routes: the reread
            // record may reference tasks this principal cannot see.
            if state.hosted_is_gated() {
                if let Some(value) = task_value.as_mut() {
                    let visible_tasks = state.hosted_visible_tasks(
                        context,
                        task::load_tasks(&project).unwrap_or_default(),
                    );
                    let visible_documents = state.hosted_visible_documents_in(context, &project);
                    let prefix = project
                        .config
                        .task_prefix
                        .clone()
                        .unwrap_or_else(|| "task".to_string());
                    state.hosted_scrub_task_value(
                        value,
                        &visible_tasks,
                        &visible_documents,
                        &prefix,
                    );
                }
            }
            let confirmed = verification.confirmed;
            let status_code = if confirmed {
                StatusCode::OK
            } else {
                StatusCode::CONFLICT
            };
            json_response(
                status_code,
                json!({
                    "tool": "update_task_status",
                    "task": task_value,
                    "verification": verification.to_json(),
                    "generation": state.webmcp.generation(),
                }),
            )
        }
        Ok(Err(error)) => mutation_response(&error),
        Err(error) => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            &format!("the task update stopped unexpectedly: {error}"),
        ),
    }
}

async fn execute_search_tasks(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    arguments: &Value,
) -> Response {
    let query = match required_string(arguments, "query") {
        Ok(query) => query.to_ascii_lowercase(),
        Err(response) => return response,
    };
    let limit = arguments
        .get("limit")
        .and_then(Value::as_f64)
        .map(|value| value.trunc() as usize)
        .filter(|value| *value > 0)
        .unwrap_or(15)
        .clamp(1, 50);
    let project = state.project.read().expect("project lock").clone();
    let mut tasks =
        state.hosted_visible_tasks(context, task::load_tasks(&project).unwrap_or_default());
    tasks.retain(|task| {
        let haystack = format!(
            "{} {} {} {} {} {}",
            task.id,
            task.title,
            task.status,
            task.assignee.join(" "),
            task.labels.join(" "),
            task.description
        )
        .to_ascii_lowercase();
        query.split_whitespace().all(|term| haystack.contains(term))
    });
    tasks.sort_by(|left, right| task::compare_task_ids(&left.id, &right.id));
    tasks.truncate(limit);
    let results: Vec<Value> = tasks
        .iter()
        .map(|task| {
            json!({
                "id": task.id,
                "title": task.title,
                "status": task.status,
                "assignee": task.assignee,
                "labels": task.labels,
                "priority": task.priority,
                "type": task.task_type,
            })
        })
        .collect();
    json_response(
        StatusCode::OK,
        json!({
            "tool": "search_tasks",
            "query": query,
            "results": results,
            "generation": state.webmcp.generation(),
        }),
    )
}


/// Optional string argument of one parity read tool (HDB-362);
/// a non-string value is a 400, never a silent default.
fn parity_string_arg(arguments: &Value, field: &str) -> Result<Option<String>, Response> {
    match arguments.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(error_response(
            StatusCode::BAD_REQUEST,
            &format!("Tool input field \"{field}\" must be a string."),
        )),
    }
}

/// Integer argument of one parity read tool through the shared
/// limit parser spelling (HDB-362).
fn parity_int_arg(arguments: &Value, field: &str) -> Result<Option<String>, Response> {
    match arguments.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => match number.as_f64() {
            Some(value) if value.fract() == 0.0 => Ok(Some((value as i64).to_string())),
            _ => Err(error_response(
                StatusCode::BAD_REQUEST,
                &format!("Tool input field \"{field}\" must be an integer."),
            )),
        },
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(error_response(
            StatusCode::BAD_REQUEST,
            &format!("Tool input field \"{field}\" must be an integer."),
        )),
    }
}

/// Gated refusal of one parity read, identical to the GUI routes:
/// a gated state without a verified context answers 404 with no
/// counts (the tool session above already binds the principal, so
/// this is defense in depth with the same outward answer).
fn parity_gated_refusal(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
) -> Option<Response> {
    if state.hosted.is_some() && LocalApiState::hosted_context(context).is_none() {
        Some(error_response(StatusCode::NOT_FOUND, "task not found"))
    } else {
        None
    }
}

fn parity_query_error(error: &crate::query_core::QueryError) -> Response {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::BAD_REQUEST);
    error_response(status, error.message())
}

/// Executes the `board_cards` read tool through the same core read
/// as `GET /api/board/cards` (HDB-362). Read-only: no consent.
async fn execute_board_cards(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    arguments: &Value,
) -> Response {
    if let Some(refusal) = parity_gated_refusal(state, context) {
        return refusal;
    }
    let status_id = match parity_string_arg(arguments, "statusId") {
        Ok(value) => value.filter(|v| !v.trim().is_empty()),
        Err(response) => return response,
    };
    if arguments
        .get("statusId")
        .and_then(Value::as_str)
        .is_some_and(|v| v.trim().is_empty())
    {
        return error_response(StatusCode::BAD_REQUEST, "invalid statusId");
    }
    let limit_raw = match parity_int_arg(arguments, "limit") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let limit = match crate::query_core::parse_limit_value(limit_raw.as_deref()) {
        Ok(value) => value,
        Err(error) => return parity_query_error(&error),
    };
    let after = match parity_string_arg(arguments, "after") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let request = crate::query_core::BoardCardsRequest {
        status_id,
        limit,
        after,
    };
    match super::board_cards::read_board_cards(state, context, &request) {
        Ok(read) => json_response(StatusCode::OK, super::board_cards::card_page_json(&read)),
        Err(error) => error.into_response(),
    }
}

/// Executes the `history_tasks` read tool through the same core
/// read as `GET /api/history/tasks` (HDB-362). Read-only.
async fn execute_history_tasks(
    state: &LocalApiState,
    context: &Option<Extension<VerifiedContext>>,
    arguments: &Value,
) -> Response {
    if let Some(refusal) = parity_gated_refusal(state, context) {
        return refusal;
    }
    let text = |field: &str| -> Result<Option<String>, Response> {
        Ok(parity_string_arg(arguments, field)?.filter(|v| !v.trim().is_empty()))
    };
    let scope_raw = match text("scope") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let scope = match crate::query_core::parse_history_scope(scope_raw.as_deref()) {
        Ok(value) => value,
        Err(error) => return parity_query_error(&error),
    };
    let unknown_date = match arguments.get("unknownDate") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(Value::String(raw)) => {
            match crate::query_core::parse_unknown_date(Some(raw)) {
                Ok(value) => value,
                Err(error) => return parity_query_error(&error),
            }
        }
        Some(_) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                "Tool input field \"unknownDate\" must be a boolean.",
            )
        }
    };
    let tz_raw = match parity_int_arg(arguments, "tzOffsetMinutes") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let tz_offset_minutes = match crate::query_core::parse_tz_offset_minutes(tz_raw.as_deref()) {
        Ok(value) => value,
        Err(error) => return parity_query_error(&error),
    };
    let limit_raw = match parity_int_arg(arguments, "limit") {
        Ok(value) => value,
        Err(response) => return response,
    };
    let limit = match crate::query_core::parse_limit_value(limit_raw.as_deref()) {
        Ok(value) => value,
        Err(error) => return parity_query_error(&error),
    };
    let mut request = crate::query_core::HistoryTasksRequest {
        scope,
        from: None,
        until: None,
        q: None,
        assignee: None,
        tag: None,
        milestone: None,
        unknown_date,
        tz_offset_minutes,
        limit,
        after: None,
    };
    for field in ["from", "until", "q", "assignee", "tag", "milestone"] {
        let value = match text(field) {
            Ok(value) => value,
            Err(response) => return response,
        };
        match field {
            "from" => request.from = value,
            "until" => request.until = value,
            "q" => request.q = value,
            "assignee" => request.assignee = value,
            "tag" => request.tag = value,
            _ => request.milestone = value,
        }
    }
    request.after = match parity_string_arg(arguments, "after") {
        Ok(value) => value,
        Err(response) => return response,
    };
    match super::board_cards::read_history_tasks(state, context, &request) {
        Ok(read) => json_response(StatusCode::OK, super::board_cards::card_page_json(&read)),
        Err(error) => error.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> WebMcpSessions {
        WebMcpSessions::new()
    }

    #[test]
    fn consent_permits_are_single_use_and_argument_bound() {
        let sessions = registry();
        let token = sessions.issue("alice", "scope-a");
        let digest = sessions
            .validate(&token, "alice", "scope-a")
            .expect("valid");
        let args = json!({ "title": "Write the bridge" });
        let permit =
            sessions.grant_consent(&digest, "create_task", &args_digest("create_task", &args));
        // Other arguments are not covered.
        let other = json!({ "title": "Different task" });
        assert_eq!(
            sessions
                .consume_consent(
                    &permit,
                    &digest,
                    "create_task",
                    &args_digest("create_task", &other)
                )
                .expect_err("mismatch must refuse"),
            Refusal::ConsentMismatch
        );
        // The covered call consumes the permit exactly once.
        sessions
            .consume_consent(
                &permit,
                &digest,
                "create_task",
                &args_digest("create_task", &args),
            )
            .expect("covered call consumes");
        assert_eq!(
            sessions
                .consume_consent(
                    &permit,
                    &digest,
                    "create_task",
                    &args_digest("create_task", &args)
                )
                .expect_err("replay must refuse"),
            Refusal::ConsentConsumed
        );
        // No permit id at all is a consent refusal, never a pass.
        assert_eq!(
            sessions
                .consume_consent(
                    "",
                    &digest,
                    "create_task",
                    &args_digest("create_task", &args)
                )
                .expect_err("missing consent must refuse"),
            Refusal::ConsentRequired
        );
    }

    #[test]
    fn invalidation_kills_sessions_and_permits_from_before_the_change() {
        let sessions = registry();
        let token = sessions.issue("alice", "scope-a");
        let digest = sessions
            .validate(&token, "alice", "scope-a")
            .expect("valid");
        let args = json!({ "id": "TASK-1", "status": "Done" });
        let permit = sessions.grant_consent(
            &digest,
            "update_task_status",
            &args_digest("update_task_status", &args),
        );
        sessions.invalidate_all();
        // AC2: the pre-change authorization now fails closed.
        assert_eq!(
            sessions
                .validate(&token, "alice", "scope-a")
                .expect_err("stale token"),
            Refusal::UnknownSession
        );
        assert_eq!(
            sessions
                .consume_consent(
                    &permit,
                    &digest,
                    "update_task_status",
                    &args_digest("update_task_status", &args)
                )
                .expect_err("stale permit"),
            Refusal::ConsentRequired
        );
        // A fresh session after the change works in the new scope.
        let fresh = sessions.issue("alice", "scope-b");
        assert!(sessions.validate(&fresh, "alice", "scope-b").is_ok());
        assert_eq!(
            sessions
                .validate(&fresh, "alice", "scope-a")
                .expect_err("old scope"),
            Refusal::ScopeMismatch
        );
    }

    #[test]
    fn revoke_drops_only_that_session_and_principal_is_enforced() {
        let sessions = registry();
        let alice = sessions.issue("alice", "scope-a");
        let bob = sessions.issue("bob", "scope-a");
        assert_eq!(
            sessions
                .validate(&alice, "bob", "scope-a")
                .expect_err("principal"),
            Refusal::PrincipalMismatch
        );
        sessions.revoke(&alice);
        assert_eq!(
            sessions
                .validate(&alice, "alice", "scope-a")
                .expect_err("revoked"),
            Refusal::UnknownSession
        );
        assert!(sessions.validate(&bob, "bob", "scope-a").is_ok());
    }

    #[test]
    fn descriptors_match_the_bundle_tool_contract() {
        let tools = tool_descriptors();
        let names: Vec<&str> = tools
            .iter()
            .map(|tool| tool["name"].as_str().expect("name"))
            .collect();
        assert_eq!(
            names,
            [
                "create_task",
                "search_tasks",
                "board_cards",
                "history_tasks",
                "update_task_status"
            ]
        );
        assert!(tool_is_mutating("create_task"));
        assert!(tool_is_mutating("update_task_status"));
        assert!(!tool_is_mutating("search_tasks"));
        assert!(!tool_is_mutating("board_cards"));
        assert!(!tool_is_mutating("history_tasks"));
        // No credential material is ever part of a descriptor.
        let rendered = serde_json::to_string(&tools).expect("json");
        for needle in ["Bearer", "token", "password", "secret"] {
            assert!(
                !rendered.to_ascii_lowercase().contains(needle),
                "{rendered}"
            );
        }
    }
}
