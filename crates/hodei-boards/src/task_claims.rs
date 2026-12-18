//! Local-profile claim use cases shared by CLI, MCP and the local API
//! (HDB-29 / AG-01).
//!
//! Every local surface funnels claim/renew/release/explain through
//! these functions so there is exactly one eligibility implementation
//! per profile. The actor is the declared local principal supplied
//! explicitly by the caller (`--actor`, tool argument, request body);
//! it is never derived from the task assignee, an execution session or
//! a claim reference, and it carries no hosted write authority.

use hodei_boards_backlog::claims::{
    explain_eligibility, now_unix, task_revision, AuthorizationVerdict, ClaimLookup,
    ClaimStoreError, EligibilityInput, EligibilityReport, FileClaimStore,
};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    ClaimError, ClaimRecord, ClaimRequest, ClaimToken, VerifiedPrincipal, PRINCIPAL_LOCAL,
    PROVIDER_COMPATIBLE_FILE,
};

/// Default claim lease when a surface does not state one (one hour).
pub const DEFAULT_CLAIM_TTL_SECS: i64 = 3_600;

/// Builds the declared local principal for `actor`.
pub fn local_principal(actor: &str) -> Result<VerifiedPrincipal, ClaimError> {
    VerifiedPrincipal::new(
        actor.trim(),
        PRINCIPAL_LOCAL,
        None,
        PROVIDER_COMPATIBLE_FILE,
    )
}

/// Finds one task in an already-loaded corpus by shared identifier
/// equality, returning a clone with its file path for revision reads.
#[must_use]
pub fn find_task_in(tasks: &[Task], task_id: &str, project: &ProjectContext) -> Option<Task> {
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    tasks
        .iter()
        .find(|candidate| task::task_ids_equal(task_id, &candidate.id, &prefix))
        .cloned()
}

/// Acquires or renews-by-reclaim the claim of `task` for `actor`.
pub fn claim_task(
    project: &ProjectContext,
    task: &Task,
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
) -> Result<ClaimRecord, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    store.claim(ClaimRequest {
        scope: task.id.clone(),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        principal: local_principal(actor)?,
        lease_ttl_secs,
        now_unix,
        observed_revision: task_revision(task),
        delegation: None,
        delegator_may: false,
    })
}

/// Renews the lease of generation `generation` held by `actor`.
pub fn renew_task(
    project: &ProjectContext,
    task_id: &str,
    actor: &str,
    generation: u64,
    lease_ttl_secs: i64,
    now_unix: i64,
) -> Result<ClaimRecord, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    let token = ClaimToken::new(
        task_id,
        PROVIDER_COMPATIBLE_FILE,
        &local_principal(actor)?,
        generation,
    );
    store.renew(&token, lease_ttl_secs, now_unix)
}

/// Releases generation `generation` held by `actor`.
pub fn release_task(
    project: &ProjectContext,
    task_id: &str,
    actor: &str,
    generation: u64,
) -> Result<ClaimRecord, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    let token = ClaimToken::new(
        task_id,
        PROVIDER_COMPATIBLE_FILE,
        &local_principal(actor)?,
        generation,
    );
    store.release(&token)
}

/// Explains eligibility of `task` over the caller's visible corpus in
/// the local profile. `visible_tasks` is the full local corpus on
/// local surfaces; hosted surfaces use their filtered corpus and the
/// hosted service instead.
pub fn explain_task(
    project: &ProjectContext,
    task: &Task,
    visible_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
) -> Result<EligibilityReport, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    let claim = store.current(&task.id)?;
    let principal = match actor {
        Some(actor) => Some(local_principal(actor)?),
        None => None,
    };
    Ok(explain_eligibility(EligibilityInput {
        task,
        visible_tasks,
        config: &project.config,
        claim: ClaimLookup::Known(claim),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        authorization: AuthorizationVerdict::LocalUnverified,
        requesting_principal: principal,
        now_unix,
        current_revision: task_revision(task),
        expose_holder: true,
    }))
}

/// Current local time for claim surfaces that do not inject one.
#[must_use]
pub fn claim_now() -> i64 {
    now_unix()
}
