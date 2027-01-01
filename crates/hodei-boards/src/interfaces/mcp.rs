//! MCP-style hosted entry point.
//!
//! The transport supplies credentials through the `PrincipalAuthenticator`
//! port; the tool call may carry client hints (requested account, assignee,
//! claim) that are deliberately ignored for identity and tenant derivation.

use hodei_authz::{Credentials, PrincipalAuthenticator};
use hodei_boards_backlog::search::{SearchTypes, TaskFilterOptions};
use hodei_hrn::Hrn;
use serde_json::{json, Value};

use super::{authenticate, InterfaceError, ScopeRequest, ScopeResolution};
use crate::hosted::{HostedError, HostedQueryService};
use crate::interfaces::local_api::snapshot_task_json;
use crate::registry::RegistryService;

/// Tool call received over MCP.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    /// Requested scope resolution.
    pub request: ScopeRequest,
    /// Client-supplied account hint. Never used as identity.
    pub requested_account: Option<String>,
    /// Client-supplied assignee. Never used as identity.
    pub assignee: Option<String>,
    /// Client-supplied claim reference. Never used as identity.
    pub claim: Option<String>,
}

/// Authenticates the caller and executes one MCP tool call.
///
/// `requested_account`, `assignee` and `claim` are intentionally unused:
/// the actor and tenant come only from the verified context.
pub async fn call_tool(
    authenticator: &dyn PrincipalAuthenticator,
    credentials: &Credentials,
    registry: &RegistryService,
    call: ToolCall,
) -> Result<ScopeResolution, InterfaceError> {
    let _ignored_client_hints = (&call.requested_account, &call.assignee, &call.claim);
    let context = authenticate(authenticator, credentials).await?;
    call.request
        .execute(registry, &context)
        .map_err(InterfaceError::Scope)
}

/// One hosted MCP tool call over the HST-03 query service.
///
/// The stdio MCP server remains a local-profile surface (it has no
/// credential channel and runs as the filesystem owner). Hosted MCP
/// calls arrive here with verified credentials and share the hosted
/// evaluator and filters; writes are authorized first and then
/// refused as unsupported in this entry, because hosted mutations are
/// composed through the gated compat API, not through journal
/// receipts (HDB-22 is not composed into CLI mutation flows).
#[derive(Debug, Clone, PartialEq)]
pub struct HostedToolCall {
    /// Canonical source HRN the tool acts on. Account hints inside
    /// `arguments` never override the verified account.
    pub source_hrn: String,
    /// Tool name.
    pub name: String,
    /// Tool arguments as a JSON object.
    pub arguments: Value,
}

/// Failure of a hosted MCP tool call. Messages never carry policy
/// content or withheld-record identifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostedToolError {
    /// Credentials were missing or rejected.
    Unauthenticated,
    /// The hosted use case denied or could not serve the call.
    Hosted(HostedError),
    /// The named tool is a write tool; hosted writes are not composed
    /// in this entry point (after the authorization check).
    UnsupportedTool,
    /// Arguments or the source reference are malformed (the
    /// shared core's 400). The message carries the validation
    /// detail when one is known; empty keeps the historical
    /// generic wording at the protocol seam.
    InvalidArguments(String),
    /// A paged query cursor went stale (the shared core's 409):
    /// its anchor left the view between pages. Distinguishable
    /// from `InvalidArguments` so a client restarts pagination
    /// instead of fixing its arguments; the message says so.
    StaleCursor(String),
    /// The shared claim contract refused the operation; the message
    /// carries only coordination facts, never policy content.
    Claim(String),
    /// The context builder returned a structured, content-free error
    /// document (BUDGET_INSUFFICIENT or CHECKPOINT_REJECTED).
    Context(hodei_boards_core::ContextErrorDocument),
}

impl std::fmt::Display for HostedToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthenticated => f.write_str("unauthenticated"),
            Self::Hosted(error) => error.fmt(f),
            Self::UnsupportedTool => f.write_str("unsupported hosted tool"),
            Self::InvalidArguments(message) if message.is_empty() => {
                f.write_str("invalid tool arguments")
            }
            Self::InvalidArguments(message) => write!(f, "{message}"),
            Self::StaleCursor(message) if message.is_empty() => {
                write!(f, "{}", crate::query_core::QueryError::stale_cursor().message())
            }
            Self::StaleCursor(message) => write!(f, "{message}"),
            Self::Claim(message) => write!(f, "{message}"),
            Self::Context(document) => write!(f, "{}: {}", document.code, document.message),
        }
    }
}

impl std::error::Error for HostedToolError {}

impl From<HostedError> for HostedToolError {
    fn from(error: HostedError) -> Self {
        Self::Hosted(error)
    }
}

fn hosted_claim_tool_error(error: crate::hosted_claims::HostedClaimError) -> HostedToolError {
    use crate::hosted_claims::HostedClaimError;
    match error {
        HostedClaimError::NotFound | HostedClaimError::NotAuthorized => {
            HostedToolError::Hosted(HostedError::NotFound)
        }
        HostedClaimError::Storage => HostedToolError::UnsupportedTool,
        HostedClaimError::Claim(claim_error) => HostedToolError::Claim(claim_error.to_string()),
        HostedClaimError::Hosted(hosted) => HostedToolError::Hosted(hosted),
    }
}


/// Shared-core identity of one hosted MCP call (HDB-362): the
/// verified principal and source HRN bind the cursor, exactly as
/// the gated GUI route binds its fingerprint; the project slot
/// stays empty, matching a GUI state without a workspace project.
fn hosted_query_identity(
    context: &hodei_authz::VerifiedContext,
    scope: &crate::hosted::TrustedScope,
    root: Option<&std::path::Path>,
) -> crate::query_core::QueryIdentity {
    let root_text = root
        .map(|path| {
            std::fs::canonicalize(path)
                .unwrap_or_else(|_| path.to_path_buf())
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_else(|| scope.source_hrn().to_string());
    crate::query_core::QueryIdentity {
        project_id: String::new(),
        root: root_text,
        source: scope.source_hrn().to_string(),
        principal: format!("{:?}", context.principal()),
    }
}

/// Project configuration for one hosted parity query: the opened
/// source project when resolvable, otherwise the declared defaults
/// materialized into `statuses` so terminal detection matches the
/// configured-status rule every surface shares.
fn hosted_query_config(
    service: &HostedQueryService,
    scope: &crate::hosted::TrustedScope,
    root: Option<&std::path::Path>,
) -> hodei_boards_backlog::config::BacklogConfig {
    if let Ok(config) = service.corpus_config(scope) {
        return config;
    }
    if let Some(root) = root {
        if let Ok(project) = hodei_boards_backlog::project::ProjectContext::open(root) {
            return project.config;
        }
    }
    let mut config = hodei_boards_backlog::config::BacklogConfig::default();
    config.statuses = crate::query_core::configured_statuses(&config);
    config
}

/// Reads one integer argument of a hosted tool call as its decimal
/// spelling for the shared parsers; a fractional value is invalid.
fn hosted_int_arg(arguments: &Value, field: &str) -> Result<Option<String>, HostedToolError> {
    match arguments.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => match number.as_f64() {
            Some(value) if value.fract() == 0.0 => Ok(Some((value as i64).to_string())),
            _ => Err(HostedToolError::InvalidArguments(format!(
                "{field} must be an integer"
            ))),
        },
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(HostedToolError::InvalidArguments(format!(
            "{field} must be an integer"
        ))),
    }
}

/// Reads one string argument of a hosted tool call.
fn hosted_str_arg(arguments: &Value, field: &str) -> Result<Option<String>, HostedToolError> {
    match arguments.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(HostedToolError::InvalidArguments(format!(
            "{field} must be a string"
        ))),
    }
}

/// Maps one shared-core query failure to the hosted taxonomy
/// (HDB-362 correction): 400 keeps its validation message, 409
/// stays distinguishable as a stale cursor, exactly like the
/// local MCP `VALIDATION_ERROR`/`STALE_CURSOR` split.
fn hosted_query_error(error: crate::query_core::QueryError) -> HostedToolError {
    let message = error.message().to_string();
    if error.status() == 409 {
        HostedToolError::StaleCursor(message)
    } else {
        HostedToolError::InvalidArguments(message)
    }
}

fn hosted_search_types(task: bool, document: bool, decision: bool) -> SearchTypes {
    SearchTypes {
        task,
        document,
        decision,
    }
}

/// Executes one hosted MCP read tool through the shared query service.
pub async fn call_hosted_tool(
    authenticator: &dyn PrincipalAuthenticator,
    credentials: &Credentials,
    service: &HostedQueryService,
    call: HostedToolCall,
) -> Result<Value, HostedToolError> {
    let context = authenticate(authenticator, credentials)
        .await
        .map_err(|_| HostedToolError::Unauthenticated)?;
    let source_hrn: Hrn = call
        .source_hrn
        .parse()
        .map_err(|_| HostedToolError::InvalidArguments(String::new()))?;
    let scope = service.scope_for_source(&context, &source_hrn)?;
    let query = call
        .arguments
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("");
    match call.name.as_str() {
        "task_search" => {
            let hits = service.search(
                &context,
                &scope,
                query,
                hosted_search_types(true, false, false),
                &TaskFilterOptions::default(),
                None,
            )?;
            Ok(Value::Array(
                hits.iter()
                    .map(|hit| json!({"id": hit.id, "title": hit.title, "score": hit.score}))
                    .collect(),
            ))
        }
        "board_cards" => {
            // Parity read (HDB-362): the visible hosted corpus feeds
            // the shared query core, so the ID sequence matches the
            // gated GUI board over the same snapshot. Authorization
            // runs first (`list_tasks` applies the hosted filter);
            // a caller without source access already failed at
            // `scope_for_source` above and learns no counts here.
            let root = service.project_root(&scope);
            let config = hosted_query_config(service, &scope, root.as_deref());
            let configured = crate::query_core::configured_statuses(&config);
            let identity = hosted_query_identity(&context, &scope, root.as_deref());
            let status_id = hosted_str_arg(&call.arguments, "statusId")?;
            // Blank statusId is a validation error on every
            // surface (HTTP, CLI, WebMCP give 400); never a silent
            // global read.
            if status_id
                .as_deref()
                .is_some_and(|value| value.trim().is_empty())
            {
                return Err(HostedToolError::InvalidArguments(
                    "invalid statusId".to_string(),
                ));
            }
            let limit_raw = hosted_int_arg(&call.arguments, "limit")?;
            let limit = crate::query_core::parse_limit_value(limit_raw.as_deref())
                .map_err(hosted_query_error)?;
            let request = crate::query_core::BoardCardsRequest {
                status_id,
                limit,
                after: hosted_str_arg(&call.arguments, "after")?,
            };
            let visible: Vec<hodei_boards_backlog::task::Task> = service
                .list_tasks(&context, &scope)?
                .into_iter()
                .map(|(task, _readiness)| task)
                .filter(|task| !task.archived)
                .collect();
            let page = crate::query_core::board_cards_page(
                visible,
                &configured,
                &config,
                &identity,
                &request,
            )
            .map_err(hosted_query_error)?;
            Ok(crate::query_core::page_json(&page, &identity.root))
        }
        "history_tasks" => {
            let root = service.project_root(&scope);
            let config = hosted_query_config(service, &scope, root.as_deref());
            let configured = crate::query_core::configured_statuses(&config);
            let identity = hosted_query_identity(&context, &scope, root.as_deref());
            let text = |field: &str| -> Result<Option<String>, HostedToolError> {
                Ok(hosted_str_arg(&call.arguments, field)?
                    .filter(|value| !value.trim().is_empty()))
            };
            let scope_kind = crate::query_core::parse_history_scope(text("scope")?.as_deref())
                .map_err(hosted_query_error)?;
            let unknown_date = match call.arguments.get("unknownDate") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(value)) => *value,
                Some(Value::String(raw)) => {
                    crate::query_core::parse_unknown_date(Some(raw))
                        .map_err(hosted_query_error)?
                }
                Some(_) => return Err(HostedToolError::InvalidArguments(String::new())),
            };
            let tz_raw = hosted_int_arg(&call.arguments, "tzOffsetMinutes")?;
            let tz_offset_minutes =
                crate::query_core::parse_tz_offset_minutes(tz_raw.as_deref())
                    .map_err(hosted_query_error)?;
            let limit_raw = hosted_int_arg(&call.arguments, "limit")?;
            let limit = crate::query_core::parse_limit_value(limit_raw.as_deref())
                .map_err(hosted_query_error)?;
            let request = crate::query_core::HistoryTasksRequest {
                scope: scope_kind,
                from: text("from")?,
                until: text("until")?,
                q: text("q")?,
                assignee: text("assignee")?,
                tag: text("tag")?,
                milestone: text("milestone")?,
                unknown_date,
                tz_offset_minutes,
                limit,
                after: hosted_str_arg(&call.arguments, "after")?,
            };
            let visible: Vec<hodei_boards_backlog::task::Task> = service
                .list_tasks(&context, &scope)?
                .into_iter()
                .map(|(task, _readiness)| task)
                .collect();
            let mut active_visible: Vec<hodei_boards_backlog::task::Task> = Vec::new();
            let mut archived_visible: Vec<hodei_boards_backlog::task::Task> = Vec::new();
            for task in visible {
                if task.archived {
                    archived_visible.push(task);
                } else {
                    active_visible.push(task);
                }
            }
            let page = crate::query_core::history_tasks_page(
                active_visible,
                archived_visible,
                &configured,
                &config,
                &identity,
                &request,
            )
            .map_err(hosted_query_error)?;
            Ok(crate::query_core::page_json(&page, &identity.root))
        }
        "document_search" => {
            let hits = service.search(
                &context,
                &scope,
                query,
                hosted_search_types(false, true, true),
                &TaskFilterOptions::default(),
                None,
            )?;
            Ok(Value::Array(
                hits.iter()
                    .map(|hit| {
                        json!({"kind": hit.kind, "id": hit.id, "title": hit.title, "score": hit.score})
                    })
                    .collect(),
            ))
        }
        "get_task" => {
            let task_id = call
                .arguments
                .get("taskId")
                .and_then(Value::as_str)
                .ok_or(HostedToolError::InvalidArguments(String::new()))?;
            let task = service.get_task(&context, &scope, task_id)?;
            // References to withheld tasks are scrubbed before
            // serialization (HDB-27 reopening criterion 4), exactly
            // as on the hosted HTTP surfaces.
            let visible_ids: Vec<String> = service
                .list_tasks(&context, &scope)
                .unwrap_or_default()
                .into_iter()
                .map(|(visible, _)| visible.id)
                .collect();
            let visible_documents = service.list_documents(&context, &scope).unwrap_or_default();
            let mut value = snapshot_task_json(&task);
            crate::hosted::scrub_task_references(
                &mut value,
                &visible_ids,
                &visible_documents,
                "task",
            );
            Ok(value)
        }
        "task_evidence_list" => {
            let task_id = call
                .arguments
                .get("taskId")
                .and_then(Value::as_str)
                .ok_or(HostedToolError::InvalidArguments(String::new()))?;
            // Visibility first (HDB-27): get_task answers only from
            // the caller's visible corpus and fails with the same
            // generic not-found for withheld tasks, so a withheld
            // task's evidence file is never even opened here.
            let task = service.get_task(&context, &scope, task_id)?;
            // The evidence store derives from the configured project
            // root of the trusted source, never from task file-path
            // ancestors (fifth fix wave): an ancestor directory named
            // `tasks` outside the root must not move `.evidence`
            // outside the checkout, and legacy `completed/` tasks
            // still resolve the in-root store. Confinement uses the
            // same canonical criterion as the other hosted seams.
            let empty_view = |task: &hodei_boards_backlog::task::Task| {
                json!({
                    "taskId": task.id,
                    "taskStatus": task.status,
                    "criteria": [],
                    "historical": [],
                    "note": "evidence store not resolvable for this source in the hosted profile"
                })
            };
            let Some(root) = service.project_root(&scope) else {
                return Ok(empty_view(&task));
            };
            let Ok(project) = hodei_boards_backlog::project::ProjectContext::open(&root) else {
                return Ok(empty_view(&task));
            };
            let store = hodei_boards_backlog::evidence::FileEvidenceStore::for_project(&project);
            let evidence_dir = store.evidence_dir_path();
            if std::fs::symlink_metadata(&evidence_dir).is_ok()
                && !crate::hosted_isolation::dir_within_root(&project.root, &evidence_dir)
            {
                return Err(HostedToolError::Hosted(HostedError::NotFound));
            }
            let record_path = store.record_path(&task.id);
            if std::fs::symlink_metadata(&record_path).is_ok()
                && !crate::hosted_isolation::file_confined_to_root(
                    &project.root,
                    &record_path,
                    &[evidence_dir],
                )
            {
                return Err(HostedToolError::Hosted(HostedError::NotFound));
            }
            let records = store
                .load(&task.id)
                .map_err(|_| HostedToolError::Hosted(HostedError::NotFound))?;
            // The store file holds only this (visible) task's
            // records, so nothing about withheld tasks can leak.
            let report = crate::task_evidence::view_with_records(&task, &records, &project.root);
            Ok(serde_json::to_value(&report).unwrap_or(Value::Null))
        }
        "task_context_capsule" => {
            let task_id = call
                .arguments
                .get("taskId")
                .or_else(|| call.arguments.get("id"))
                .and_then(Value::as_str)
                .ok_or(HostedToolError::InvalidArguments(String::new()))?;
            // Visibility first: a withheld task answers like a missing
            // one and its evidence file is never opened.
            let task = service.get_task(&context, &scope, task_id)?;
            let visible: Vec<hodei_boards_backlog::task::Task> = service
                .list_tasks(&context, &scope)
                .unwrap_or_default()
                .into_iter()
                .map(|(visible_task, _)| visible_task)
                .collect();
            // Evidence and config derive from the configured source root,
            // never from task file-path ancestors (fifth HDB-33 fix wave),
            // with the same canonical confinement as `task_evidence_list`.
            let root = service.project_root(&scope);
            let project = root
                .as_deref()
                .and_then(|root| hodei_boards_backlog::project::ProjectContext::open(root).ok());
            let config_revision = project.as_ref().map_or_else(
                || "absent".to_string(),
                crate::task_context::config_revision,
            );
            let terminal_status = project.as_ref().and_then(|project| {
                hodei_boards_backlog::task::terminal_status(&project.config).map(str::to_string)
            });
            let prefix = project
                .as_ref()
                .and_then(|project| project.config.task_prefix.clone())
                .unwrap_or_else(|| "task".to_string());
            let evidence_records = project
                .as_ref()
                .map(|project| {
                    let store =
                        hodei_boards_backlog::evidence::FileEvidenceStore::for_project(project);
                    let evidence_dir = store.evidence_dir_path();
                    if std::fs::symlink_metadata(&evidence_dir).is_ok()
                        && !crate::hosted_isolation::dir_within_root(&project.root, &evidence_dir)
                    {
                        return Vec::new();
                    }
                    let record_path = store.record_path(&task.id);
                    if std::fs::symlink_metadata(&record_path).is_ok()
                        && !crate::hosted_isolation::file_confined_to_root(
                            &project.root,
                            &record_path,
                            &[evidence_dir],
                        )
                    {
                        return Vec::new();
                    }
                    store.load(&task.id).unwrap_or_default()
                })
                .unwrap_or_default();
            let visible_documents = service.list_documents(&context, &scope).unwrap_or_default();
            let visible_ids: Vec<String> = visible
                .iter()
                .map(|candidate| candidate.id.clone())
                .collect();
            let citations = crate::task_context::hosted_documentation_citations(
                &task,
                &visible_ids,
                &visible_documents,
                &prefix,
            );
            let diagnostic = service.diagnostic();
            let input = crate::task_context::AuthorizedContextInput {
                account: scope.account().to_string(),
                source_id: scope.source_hrn().resource_path().to_string(),
                project_id: scope
                    .project_hrn()
                    .map(|hrn| hrn.resource_path().to_string()),
                profile: crate::task_context::ContextAuthorityProfile::Hosted {
                    subject: context.principal().subject().as_str().to_string(),
                    policy_revision: diagnostic.revision.clone(),
                    policy_schema: diagnostic.schema_version.clone(),
                    policy_count: diagnostic.policy_count,
                },
                task_bytes: crate::task_context::task_file_bytes(&task),
                task,
                authorized_tasks: visible,
                evidence_records,
                config_revision,
                citations,
                terminal_status,
                hosted: true,
                git_revision: None,
                git_dirty: None,
                external_generations: Vec::new(),
            };
            let mut request = crate::task_context::ContextRequestParams::new(
                String::new(),
                crate::task_claims::claim_now(),
            );
            request.budget = call
                .arguments
                .get("budget")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .unwrap_or(hodei_boards_core::DEFAULT_BUDGET_BYTES);
            request.max_checkpoint_age_secs = call
                .arguments
                .get("maxAgeSeconds")
                .and_then(Value::as_i64)
                .filter(|value| *value > 0)
                .unwrap_or(hodei_boards_core::DEFAULT_CHECKPOINT_MAX_AGE_SECS);
            request.checkpoint = match call.arguments.get("checkpoint") {
                None | Some(Value::Null) => None,
                Some(value) => Some(
                    serde_json::from_value::<hodei_boards_core::ContextCheckpoint>(value.clone())
                        .map_err(|_| HostedToolError::InvalidArguments(String::new()))?,
                ),
            };
            match crate::task_context::build_hosted(input, &request) {
                Ok(capsule) => Ok(serde_json::to_value(&capsule).unwrap_or(Value::Null)),
                Err(crate::task_context::TaskContextError::NotFound) => {
                    Err(HostedToolError::Hosted(HostedError::NotFound))
                }
                Err(error) => match crate::task_context::error_document(&error) {
                    Some(document) => Err(HostedToolError::Context(document)),
                    None => Err(HostedToolError::Hosted(HostedError::Storage)),
                },
            }
        }
        "counts" => {
            let counts = service.counts(&context, &scope)?;
            Ok(json!({
                "totalTasks": counts.total_tasks,
                "byStatus": counts.by_status,
                "byPriority": counts.by_priority,
                "withheld": counts.withheld.to_json(),
            }))
        }
        "diagnostics" => Ok(service.diagnostic().to_json()),
        "task_explain_eligibility" => {
            let task_id = call
                .arguments
                .get("taskId")
                .and_then(Value::as_str)
                .ok_or(HostedToolError::InvalidArguments(String::new()))?;
            let report = service
                .explain_task_eligibility(
                    &context,
                    &scope,
                    task_id,
                    crate::hosted_claims::now_unix(),
                    None,
                )
                .await
                .map_err(hosted_claim_tool_error)?;
            Ok(hodei_boards_backlog::claims::eligibility_json(&report))
        }
        "task_semantic_explain" => {
            let task_id = call
                .arguments
                .get("taskId")
                .or_else(|| call.arguments.get("id"))
                .and_then(Value::as_str)
                .ok_or(HostedToolError::InvalidArguments(String::new()))?;
            let budget = crate::semantic_query::SemanticBudgetRequest::from_i64s(
                call.arguments.get("maxDepth").and_then(Value::as_i64),
                call.arguments.get("maxNodes").and_then(Value::as_i64),
                call.arguments.get("maxTimeMs").and_then(Value::as_i64),
                call.arguments.get("pageSize").and_then(Value::as_i64),
                call.arguments.get("pageOffset").and_then(Value::as_i64),
            );
            let explanation = service
                .explain_task_semantic(
                    &context,
                    &scope,
                    task_id,
                    budget,
                    crate::hosted_claims::now_unix(),
                    None,
                )
                .await
                .map_err(hosted_claim_tool_error)?;
            Ok(serde_json::to_value(&explanation).unwrap_or(Value::Null))
        }
        "task_claim" | "task_renew" | "task_release" => {
            let task_id = call
                .arguments
                .get("taskId")
                .and_then(Value::as_str)
                .ok_or(HostedToolError::InvalidArguments(String::new()))?;
            // Canonical id and visibility come from the shared
            // hosted task view; the claim scope is that canonical id.
            let task = service.get_task(&context, &scope, task_id)?;
            let now = crate::hosted_claims::now_unix();
            let ttl = call
                .arguments
                .get("leaseTtlSeconds")
                .and_then(Value::as_i64)
                .unwrap_or(crate::task_claims::DEFAULT_CLAIM_TTL_SECS);
            let record = match call.name.as_str() {
                "task_claim" => {
                    service
                        .claim_task(&context, &scope, &task.id, ttl, now)
                        .await
                }
                _ => {
                    let generation = call
                        .arguments
                        .get("generation")
                        .and_then(Value::as_u64)
                        .ok_or(HostedToolError::InvalidArguments(String::new()))?;
                    let principal = crate::hosted_claims::claim_principal(&context)
                        .map_err(hosted_claim_tool_error)?;
                    let token = hodei_boards_core::ClaimToken::new(
                        task.id.clone(),
                        hodei_boards_core::PROVIDER_HOSTED_SQL,
                        &principal,
                        generation,
                    );
                    if call.name.as_str() == "task_renew" {
                        service
                            .renew_task(&context, &scope, &task.id, &token, ttl, now)
                            .await
                    } else {
                        service
                            .release_task(&context, &scope, &task.id, &token)
                            .await
                    }
                }
            }
            .map_err(hosted_claim_tool_error)?;
            Ok(hodei_boards_backlog::claims::claim_record_json(
                &record,
                hodei_boards_backlog::claims::CLAIM_SCOPE_SHARED_SERVICE,
            ))
        }
        "create_task" | "update_task" | "archive_task" | "delete_task" => {
            if !service.authorizer().can_write_source(&context, &scope) {
                return Err(HostedToolError::Hosted(HostedError::NotFound));
            }
            Err(HostedToolError::UnsupportedTool)
        }
        _ => Err(HostedToolError::UnsupportedTool),
    }
}
