//! Execution center (HDB-329 / R9-22): the Studio «Ejecuciones»
//! surface over the INT-01 execution outbox (`task_execution`),
//! with no parallel store and no contract change. Issuing reuses
//! the deterministic local identity, so re-issuing the same task
//! revision and criterion replays the same request instead of
//! minting a second one; delivery goes to the deterministic
//! reference executor held by the server process (a simulation,
//! never a Fabric publication) with the same lost-response and
//! reconcile-before-re-emission semantics as the CLI. The
//! Fabric provider is reported exactly as this build sees it:
//! without a configured endpoint and the `fabric-wire`
//! transport there is no provider, and the center says so
//! instead of dressing a simulated result as a publication.

use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{ExecutionRoute, ReferenceExecutor};
use serde_json::{json, Value};

use crate::task_execution::{
    build_local_request, current_binding, deterministic_request_id, open_local,
    resolve_task_identity, ExecutionServiceError,
};

/// Failure of an execution-center call. The service errors keep
/// their value-free contract; task-load failures surface as a
/// plain server failure without corpus values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionCenterError {
    /// The INT-01 execution service refused or failed.
    Service(ExecutionServiceError),
    /// No task with that identity in the served project.
    TaskNotFound(String),
    /// No issued request with that identity for the task.
    RequestNotFound(String),
    /// The request exists but is bound to another task.
    RequestNotBoundToTask {
        /// Request identity the caller presented.
        request_id: String,
        /// Task identity the caller presented.
        task_id: String,
    },
    /// The task corpus could not be loaded.
    TasksUnavailable(String),
}

impl std::fmt::Display for ExecutionCenterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Service(error) => write!(f, "{error}"),
            Self::TaskNotFound(task_id) => write!(f, "task {task_id} not found"),
            Self::RequestNotFound(request_id) => {
                write!(f, "execution request {request_id} not found")
            }
            Self::RequestNotBoundToTask {
                request_id,
                task_id,
            } => write!(
                f,
                "execution request {request_id} is not bound to task {task_id}"
            ),
            Self::TasksUnavailable(message) => write!(f, "task corpus unavailable: {message}"),
        }
    }
}

impl std::error::Error for ExecutionCenterError {}

impl From<ExecutionServiceError> for ExecutionCenterError {
    fn from(error: ExecutionServiceError) -> Self {
        Self::Service(error)
    }
}

/// Whether this build can actually drive a Fabric provider.
/// Mirrors the CLI driver selection (`task fabric`): a real
/// wire transport exists only in `fabric-wire` builds with
/// `HODEI_BOARDS_FABRIC_ENDPOINT` configured; anything else is
/// an honest not-run, never a fabricated receipt.
#[must_use]
pub fn fabric_availability() -> Value {
    let endpoint = std::env::var("HODEI_BOARDS_FABRIC_ENDPOINT")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let wire = cfg!(feature = "fabric-wire");
    let (enabled, reason) = if !wire {
        (
            false,
            "Fabric no disponible en este servidor: el build no incluye el transporte fabric-wire (sin proveedor)",
        )
    } else if endpoint.is_none() {
        (
            false,
            "Fabric no disponible en este servidor: no hay endpoint configurado (sin proveedor)",
        )
    } else {
        (true, "Fabric configurado en este servidor")
    };
    json!({
        "enabled": enabled,
        "reason": reason,
        "endpointConfigured": endpoint.is_some(),
        "wireTransport": wire,
        "simulation": true,
        "note": "El ejecutor de referencia es una simulación determinista: su resultado no es una publicación de Fabric ni acredita el criterio.",
        "cursor": Value::Null,
        "publication": Value::Null,
    })
}

fn load_task(project: &ProjectContext, task_id: &str) -> Result<Task, ExecutionCenterError> {
    let tasks = task::load_tasks(project)
        .map_err(|error| ExecutionCenterError::TasksUnavailable(error.to_string()))?;
    tasks
        .into_iter()
        .find(|task| task::task_ids_equal(&task.id, task_id, "task"))
        .ok_or_else(|| ExecutionCenterError::TaskNotFound(task_id.to_string()))
}

fn load_tasks(project: &ProjectContext) -> Result<Vec<Task>, ExecutionCenterError> {
    task::load_tasks(project)
        .map_err(|error| ExecutionCenterError::TasksUnavailable(error.to_string()))
}

fn harness_counts(harness: &ReferenceExecutor, request_id: &str) -> Value {
    json!({
        "deliveries": harness.delivery_count(request_id),
        "effects": harness.effect_count(request_id),
        "perProcess": true,
    })
}

async fn entry_for(
    project: &ProjectContext,
    task: &Task,
    request_id: &str,
    criterion_index: Option<u32>,
    harness: &ReferenceExecutor,
    now_unix: i64,
) -> Result<Value, ExecutionCenterError> {
    let service = open_local(project)?;
    let Some(request) = service.read_request(request_id).await? else {
        return Err(ExecutionCenterError::RequestNotFound(request_id.to_string()));
    };
    let current = current_binding(project, task)?;
    let projection = service.projection(request_id, &current, false, now_unix).await?;
    let criterion_text = request.criterion.criterion_text.clone();
    Ok(json!({
        "taskId": task.id,
        "taskTitle": task.title,
        "criterionIndex": criterion_index.or(request.criterion.criterion_index),
        "criterionText": criterion_text,
        "requestId": request.request_id,
        "route": request.route.as_str(),
        "stale": request.task_revision != current.task_revision,
        "request": request,
        "projection": projection,
        "harness": harness_counts(harness, request_id),
    }))
}

/// Lists the issued requests visible from the center: the
/// deterministic identity of every criterion of every task in
/// the corpus, plus any still-pending outbox row the scan did
/// not surface. A request bound to a superseded task revision
/// stays listed and marked `stale`; its receipts are history,
/// never a current result.
pub async fn list_executions(
    project: &ProjectContext,
    harness: &ReferenceExecutor,
    now_unix: i64,
) -> Result<Value, ExecutionCenterError> {
    let service = open_local(project)?;
    let tasks = load_tasks(project)?;
    let mut entries = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for task in &tasks {
        let current = current_binding(project, task)?;
        let identity = resolve_task_identity(project, task);
        for (position, hash) in current.criterion_hashes.iter().enumerate() {
            let request_id = deterministic_request_id(&identity, &current.task_revision, hash);
            if service.read_request(&request_id).await?.is_some() {
                let entry = entry_for(
                    project,
                    task,
                    &request_id,
                    Some(position as u32 + 1),
                    harness,
                    now_unix,
                )
                .await?;
                seen.push(request_id);
                entries.push(entry);
            }
        }
    }
    for request_id in service.pending_requests().await? {
        if seen.contains(&request_id) {
            continue;
        }
        let Some(request) = service.read_request(&request_id).await? else {
            continue;
        };
        let Some(task) = tasks
            .iter()
            .find(|task| task::task_ids_equal(&task.id, &request.identity.task_id, "task"))
        else {
            continue;
        };
        entries.push(
            entry_for(project, task, &request_id, None, harness, now_unix).await?,
        );
        seen.push(request_id);
    }
    entries.sort_by(|left, right| {
        left["taskId"]
            .as_str()
            .cmp(&right["taskId"].as_str())
            .then_with(|| {
                left["criterionIndex"]
                    .as_u64()
                    .unwrap_or(0)
                    .cmp(&right["criterionIndex"].as_u64().unwrap_or(0))
            })
            .then_with(|| {
                left["requestId"]
                    .as_str()
                    .cmp(&right["requestId"].as_str())
            })
    });
    Ok(json!({
        "executions": entries,
        "fabric": fabric_availability(),
    }))
}

/// Issues the deterministic request for one criterion through
/// the durable outbox. Re-issuing the same binding replays the
/// same identity (`replayed: true`); a different payload under
/// the same identity fails closed in the service.
pub async fn issue_execution(
    project: &ProjectContext,
    task_id: &str,
    criterion_index: u32,
    actor: &str,
    harness: &ReferenceExecutor,
    now_unix: i64,
) -> Result<Value, ExecutionCenterError> {
    let task = load_task(project, task_id)?;
    let service = open_local(project)?;
    let request = build_local_request(
        project,
        &task,
        criterion_index,
        actor,
        ExecutionRoute::ReferenceHarness,
        None,
        None,
        3,
        now_unix,
    )?;
    let issued = service.issue(&request, false, now_unix).await?;
    let current = current_binding(project, &task)?;
    let projection = service
        .projection(&issued.request.request_id, &current, false, now_unix)
        .await?;
    Ok(json!({
        "request": issued.request,
        "replayed": issued.replayed,
        "generation": issued.generation,
        "projection": projection,
        "harness": harness_counts(harness, &issued.request.request_id),
        "fabric": fabric_availability(),
    }))
}

async fn bound_request(
    project: &ProjectContext,
    task_id: &str,
    request_id: &str,
) -> Result<(Task, crate::task_execution::ExecutionService), ExecutionCenterError> {
    let task = load_task(project, task_id)?;
    let service = open_local(project)?;
    let Some(request) = service.read_request(request_id).await? else {
        return Err(ExecutionCenterError::RequestNotFound(request_id.to_string()));
    };
    if !task::task_ids_equal(&request.identity.task_id, &task.id, "task") {
        return Err(ExecutionCenterError::RequestNotBoundToTask {
            request_id: request_id.to_string(),
            task_id: task_id.to_string(),
        });
    }
    Ok((task, service))
}

/// Reads one issued request and its delivery projection back
/// from the journal, against the binding observed now.
pub async fn read_execution(
    project: &ProjectContext,
    task_id: &str,
    request_id: &str,
    harness: &ReferenceExecutor,
    now_unix: i64,
) -> Result<Value, ExecutionCenterError> {
    let (task, service) = bound_request(project, task_id, request_id).await?;
    let current = current_binding(project, &task)?;
    let request = service
        .read_request(request_id)
        .await?
        .ok_or_else(|| ExecutionCenterError::RequestNotFound(request_id.to_string()))?;
    let projection = service.projection(request_id, &current, false, now_unix).await?;
    Ok(json!({
        "taskId": task.id,
        "taskTitle": task.title,
        "request": request,
        "projection": projection,
        "harness": harness_counts(harness, request_id),
        "fabric": fabric_availability(),
    }))
}

/// Delivers one issued request to the server-process reference
/// executor. With `lose_response` the consumer is called but
/// its response is discarded: the attempt stays journaled and
/// the projection reads `unknown-result` until reconciliation.
/// The harness lives in the server process only, exactly like
/// each CLI invocation; receipts are durable, effects are
/// per-process and stated as such.
#[allow(clippy::too_many_arguments)]
pub async fn deliver_execution(
    project: &ProjectContext,
    task_id: &str,
    request_id: &str,
    harness: &mut ReferenceExecutor,
    lose_response: bool,
    now_unix: i64,
) -> Result<Value, ExecutionCenterError> {
    let (task, service) = bound_request(project, task_id, request_id).await?;
    let current = current_binding(project, &task)?;
    let report = service
        .deliver(request_id, harness, &current, false, now_unix, lose_response)
        .await?;
    let projection = service.projection(request_id, &current, false, now_unix).await?;
    Ok(json!({
        "delivery": report,
        "projection": projection,
        "harness": harness_counts(harness, request_id),
        "fabric": fabric_availability(),
    }))
}

/// Reconciles a lost response before any re-emission, with the
/// CLI semantics: first the stored receipts and the consumer
/// lookup; only when that lookup confirms the consumer holds
/// nothing (for example a fresh server process after a restart)
/// may one delivery re-emit, and the re-emission is reported
/// openly as `reemitted: true` instead of hidden behind an
/// empty verdict.
pub async fn reconcile_execution(
    project: &ProjectContext,
    task_id: &str,
    request_id: &str,
    harness: &mut ReferenceExecutor,
    now_unix: i64,
) -> Result<Value, ExecutionCenterError> {
    let (task, service) = bound_request(project, task_id, request_id).await?;
    let current = current_binding(project, &task)?;
    let first = service
        .reconcile(request_id, harness, &current, false, now_unix)
        .await?;
    let (report, delivery, reemitted) = if first.reconciled {
        (first, None, false)
    } else {
        let delivery = service
            .deliver(request_id, harness, &current, false, now_unix, false)
            .await?;
        let second = service
            .reconcile(request_id, harness, &current, false, now_unix)
            .await?;
        let verdicts = if second.verdicts.is_empty() {
            delivery.verdicts.clone()
        } else {
            second.verdicts.clone()
        };
        let merged = crate::task_execution::ReconcileReport {
            request_id: request_id.to_string(),
            reconciled: second.reconciled,
            verdicts,
        };
        (merged, Some(delivery), true)
    };
    let projection = service.projection(request_id, &current, false, now_unix).await?;
    Ok(json!({
        "reconcile": report,
        "delivery": delivery,
        "reemitted": reemitted,
        "projection": projection,
        "harness": harness_counts(harness, request_id),
        "fabric": fabric_availability(),
    }))
}

