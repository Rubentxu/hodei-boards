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
//! JSON-RPC request id, method, outcome) to the in-memory receipt
//! log and to the shared audit sink, so discovery, calls and
//! cancellations are auditable after the fact.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::Router;
use hodei_authz::{Credentials, PrincipalAuthenticator};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_core::SourceId;
use hodei_hrn::Hrn;
use serde_json::{json, Value};

use crate::audit::{AuditRecord, AuditSink};
use crate::hosted::HostedQueryService;
use crate::interfaces::mcp::{call_hosted_tool, HostedToolCall, HostedToolError};
use crate::team_server::{is_revoked, Identities, RevokedDigests};

/// MCP protocol versions negotiated by this endpoint, newest first.
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 2] = ["2025-06-18", "2025-03-26"];

/// Session header defined by the Streamable HTTP transport.
pub const SESSION_HEADER: &str = "mcp-session-id";

/// Configuration and shared state of the remote MCP endpoint.
#[derive(Clone)]
pub struct McpRemoteConfig {
    /// Authenticator port over the team identity digests; tool
    /// calls re-authenticate through it, so revocation and Cedar
    /// scope apply inside the hosted core as well.
    pub authenticator: Arc<dyn PrincipalAuthenticator>,
    /// Loaded team identities (digest lookup, audience, scope).
    pub identities: Arc<Identities>,
    /// Shared hot-revocation set.
    pub revoked: RevokedDigests,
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
    cancelled: HashSet<String>,
}

/// Shared remote-MCP state: configuration plus the session store
/// and the correlated receipt log.
#[derive(Clone)]
pub struct McpRemoteState {
    config: McpRemoteConfig,
    sessions: Arc<Mutex<HashMap<String, Session>>>,
    receipts: Arc<Mutex<Vec<Value>>>,
    counter: Arc<AtomicU64>,
}

impl McpRemoteState {
    /// Builds the state from validated composed configuration.
    #[must_use]
    pub fn new(config: McpRemoteConfig) -> Self {
        Self {
            config,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            receipts: Arc::new(Mutex::new(Vec::new())),
            counter: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Snapshot of the correlated receipt log (one entry per
    /// endpoint decision, including cancellations).
    #[must_use]
    pub fn receipts(&self) -> Vec<Value> {
        self.receipts
            .lock()
            .map_or_else(|_| Vec::new(), |log| log.clone())
    }

    /// Expected audience of this endpoint.
    #[must_use]
    pub fn audience(&self) -> &str {
        &self.config.audience
    }

    fn receipt(
        &self,
        subject: Option<&str>,
        session_id: Option<&str>,
        request_id: Option<&Value>,
        method: &str,
        outcome: &str,
    ) {
        let entry = json!({
            "surface": "mcp-remote",
            "subject": subject,
            "sessionId": session_id,
            "requestId": request_id,
            "method": method,
            "outcome": outcome,
        });
        if let Ok(mut log) = self.receipts.lock() {
            log.push(entry);
        }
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
    }

    fn mint_session_id(&self, subject: &str, digest: &str) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let counter = self.counter.fetch_add(1, Ordering::Relaxed);
        let seed = format!(
            "{subject}:{digest}:{nanos}:{counter}:{}",
            std::process::id()
        );
        sha256_hex(seed.as_bytes())[..32].to_string()
    }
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
    let Some(identity) = state.config.identities.user_by_digest(&digest) else {
        return reject(
            StatusCode::UNAUTHORIZED,
            "unauthenticated",
            -32001,
            "invalid bearer credential",
            None,
        );
    };
    let subject = identity.subject.clone();
    if identity.account != account {
        return reject(
            StatusCode::FORBIDDEN,
            "account_mismatch",
            -32000,
            "credential account does not match the requested scope",
            Some(subject),
        );
    }
    if !identity.allows_audience(&state.config.audience) {
        return reject(
            StatusCode::FORBIDDEN,
            "audience_rejected",
            -32000,
            "credential audience does not match this resource",
            Some(subject),
        );
    }
    if !identity.allows_project(project_id) {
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

/// Verifies that `session_id` names a live session owned by this
/// credential. Returns the rejection response on failure.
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
    let owned = {
        let sessions = state.sessions.lock();
        sessions
            .ok()
            .and_then(|map| map.get(session_id).cloned())
            .map(|session| {
                session.token_digest == auth.token_digest
                    && session.subject == auth.subject
                    && session.account == auth.account
                    && session.project_id == auth.project_id
            })
    };
    match owned {
        Some(true) => Ok(session_id.to_string()),
        Some(false) => Err(reject(
            StatusCode::FORBIDDEN,
            "foreign_session",
            "session belongs to another credential",
        )),
        None => Err(reject(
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
                    if let Ok(mut sessions) = state.sessions.lock() {
                        sessions.remove(&session_id);
                    }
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
                if let Ok(mut sessions) = state.sessions.lock() {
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
                if let Ok(mut sessions) = state.sessions.lock() {
                    if let Some(session) = sessions.get_mut(&session_id) {
                        session.cancelled.insert(cancelled.to_string());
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
    {
        let mut sessions = match state.sessions.lock() {
            Ok(sessions) => sessions,
            Err(_) => {
                return rpc_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    request_id.cloned(),
                    -32603,
                    "session store unavailable",
                );
            }
        };
        sessions.insert(
            session_id.clone(),
            Session {
                subject: auth.subject.clone(),
                account: auth.account.clone(),
                project_id: auth.project_id.clone(),
                token_digest: auth.token_digest.clone(),
                protocol_version: negotiated.clone(),
                initialized: false,
                cancelled: HashSet::new(),
            },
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
    let outcome = call_hosted_tool(
        state.config.authenticator.as_ref(),
        &Credentials::bearer(&auth.raw_token),
        state.config.hosted.as_ref(),
        call,
    )
    .await;
    match outcome {
        Ok(value) => {
            // A cancellation recorded for this request id before
            // completion is honored in the receipt: the client
            // asked to drop the result, and the audit trail says
            // so explicitly instead of reporting plain success.
            let cancelled = {
                let key = request_id
                    .as_ref()
                    .map_or_else(|| "-".into(), Value::to_string);
                state.sessions.lock().map_or(false, |sessions| {
                    sessions
                        .get(session_id)
                        .map_or(false, |s| s.cancelled.contains(&key))
                })
            };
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
        Err(HostedToolError::InvalidArguments) => {
            state.receipt(
                Some(&auth.subject),
                Some(session_id),
                request_id.as_ref(),
                "tools/call",
                "invalid_arguments",
            );
            rpc_error(StatusCode::OK, request_id, -32602, "invalid tool arguments")
        }
        Err(error) => {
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
}
