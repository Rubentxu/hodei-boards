//! Local-profile composition (HDB-186): the operational-state
//! store beside the project root, task-identity resolution, the
//! current binding and deterministic local request building.
//! Extracted verbatim from the `task_execution` facade, which
//! re-exports every public entry point at its original
//! `task_execution::` path; issuance lives in
//! [`super::dispatch`], delivery in [`super::delivery`] and the
//! deterministic demonstration in [`super::demo`].

use std::path::PathBuf;
use std::sync::Arc;

use hodei_boards_backlog::claims::task_revision;
use hodei_boards_backlog::evidence::{criterion_at, current_criteria};
use hodei_boards_backlog::extension::parse_extension;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::extension::TaskIdentity;
use hodei_boards_core::{
    context_hrn, criterion_identity, sha256_hex, CurrentBinding, ExecutionError as ContractError,
    ExecutionLimits, ExecutionRequest, ExecutionRoute, VerifiedPrincipal, PRINCIPAL_LOCAL,
    PROVIDER_COMPATIBLE_FILE,
};
use hodei_boards_store::SqliteOperationStore;

use super::{ExecutionService, ExecutionServiceError};
use crate::task_context::{default_source_id, LOCAL_ACCOUNT};

/// Operational-state database of the local profile: beside the
/// project root, never inside the canonical `backlog/` tree.
#[must_use]
pub fn local_store_path(project: &ProjectContext) -> PathBuf {
    project
        .root
        .join(".hodei-boards")
        .join("operational-state")
        .join("execution.db")
}

/// Opens the local-profile service over the project's SQLite
/// journal (same `OperationStore` contract as the hosted profile).
pub fn open_local(project: &ProjectContext) -> Result<ExecutionService, ExecutionServiceError> {
    let store = SqliteOperationStore::open_local(&local_store_path(project))?;
    let source = context_hrn(LOCAL_ACCOUNT, "BacklogSource", &default_source_id(project))
        .ok_or_else(|| ExecutionServiceError::Contract(ContractError::InvalidField("sourceKey")))?;
    ExecutionService::new(Arc::new(store), source)
}

/// Probes the local operational store for readiness: opens the SQLite
/// journal and applies its schema, so a corrupt or unreadable database
/// reports an error instead of a false ready. Opening creates the
/// operational-state directory and file when absent.
pub fn probe_local_store(project: &ProjectContext) -> Result<(), ExecutionServiceError> {
    let _store = SqliteOperationStore::open_local(&local_store_path(project))?;
    Ok(())
}

fn stored_identity(task: &Task) -> Option<TaskIdentity> {
    let content = task.raw_content.clone();
    let parsed = parse_extension(&content);
    let identity = parsed.document?.identity?;
    identity.validate().ok()?;
    if task::task_ids_equal(&identity.task_id, &task.id, "task") {
        Some(identity)
    } else {
        None
    }
}

/// Resolves the local-profile task identity the same way context
/// capsules do: persisted extension identity when present, else
/// the declared local defaults (incarnation unknown, stated).
#[must_use]
pub fn resolve_task_identity(project: &ProjectContext, task: &Task) -> TaskIdentity {
    match stored_identity(task) {
        Some(identity) if identity.account == LOCAL_ACCOUNT => identity,
        _ => TaskIdentity {
            account: LOCAL_ACCOUNT.to_string(),
            source_id: default_source_id(project),
            task_id: task.id.clone(),
            incarnation: stored_identity(task).and_then(|identity| identity.incarnation),
        },
    }
}

/// Current binding of a loaded task: file revision, incarnation and
/// criterion identities as observed now.
pub fn current_binding(
    project: &ProjectContext,
    task: &Task,
) -> Result<CurrentBinding, ExecutionServiceError> {
    let revision = task_revision(task).ok_or_else(|| {
        ExecutionServiceError::Contract(ContractError::InvalidField("taskRevision"))
    })?;
    let identity = resolve_task_identity(project, task);
    let hashes = current_criteria(task)
        .iter()
        .map(|criterion| criterion_identity(&criterion.text))
        .collect();
    Ok(CurrentBinding::new(revision, identity.incarnation, hashes))
}

fn local_actor(name: &str) -> Result<VerifiedPrincipal, ExecutionServiceError> {
    let principal = VerifiedPrincipal {
        subject: name.to_string(),
        kind: PRINCIPAL_LOCAL.to_string(),
        account: None,
    };
    principal
        .validate(PROVIDER_COMPATIBLE_FILE)
        .map_err(|_| ExecutionServiceError::Contract(ContractError::InvalidField("actor")))?;
    Ok(principal)
}

/// Deterministic default request identity for one binding: the same
/// task revision and criterion re-issue as the same request. The
/// seed is account/source/task/revision/criterion only: it
/// deliberately excludes the actor, the route, the destination,
/// the limits and the issuance instant, so the same binding asked
/// by another actor or over another route mints the same identity
/// and then fails closed at issue with a payload mismatch, never
/// as a silent second request.
#[must_use]
pub fn deterministic_request_id(
    identity: &TaskIdentity,
    task_revision: &str,
    criterion_hash: &str,
) -> String {
    let seed = format!(
        "{}/{}/{}/{task_revision}/{criterion_hash}",
        identity.account, identity.source_id, identity.task_id
    );
    format!("exec-{}", &sha256_hex(seed.as_bytes())[..24])
}

/// Builds a local-profile request from a loaded task. Direct
/// emission only: requester = effective actor = the declared local
/// actor, no delegation (the compatible-file provider verifies
/// none; hosted delegation lives in the hosted composition).
#[allow(clippy::too_many_arguments)]
pub fn build_local_request(
    project: &ProjectContext,
    task: &Task,
    criterion_index: u32,
    actor: &str,
    route: ExecutionRoute,
    destination: Option<String>,
    request_id: Option<String>,
    max_deliveries: u32,
    now_unix: i64,
) -> Result<ExecutionRequest, ExecutionServiceError> {
    let revision = task_revision(task).ok_or_else(|| {
        ExecutionServiceError::Contract(ContractError::InvalidField("taskRevision"))
    })?;
    let (hash, text) = criterion_at(task, criterion_index).ok_or_else(|| {
        ExecutionServiceError::Contract(ContractError::InvalidField("criterionIndex"))
    })?;
    let identity = resolve_task_identity(project, task);
    let principal = local_actor(actor)?;
    let request_id =
        request_id.unwrap_or_else(|| deterministic_request_id(&identity, &revision, &hash));
    Ok(ExecutionRequest {
        schema_version: hodei_boards_core::EXECUTION_SCHEMA_VERSION.to_string(),
        request_id,
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        identity,
        task_revision: revision,
        criterion: hodei_boards_core::CriterionBinding {
            criterion_hash: hash,
            criterion_text: text,
            criterion_index: Some(criterion_index),
        },
        requester: principal.clone(),
        effective_actor: principal,
        delegation: None,
        route,
        destination: destination.unwrap_or_else(|| route.as_str().to_string()),
        limits: ExecutionLimits {
            max_deliveries,
            deadline_unix: now_unix + 86_400,
        },
        work_order_ref: None,
        context_capsule_id: None,
        issued_at_unix: now_unix,
    })
}
