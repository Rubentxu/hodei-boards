//! The minimal claim authority consumed by explain and
//! next-claim paths (HDB-113), plus the local claim operations
//! issued through it.

use hodei_boards_backlog::claims::{task_revision, ClaimStoreError, FileClaimStore};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    ClaimError, ClaimRecord, ClaimRequest, VerifiedPrincipal, PRINCIPAL_LOCAL,
    PROVIDER_COMPATIBLE_FILE,
};

use super::identity::{ConfirmedReservation, SourceScope};

/// Builds the declared local principal for `actor`.
pub fn local_principal(actor: &str) -> Result<VerifiedPrincipal, ClaimError> {
    VerifiedPrincipal::new(
        actor.trim(),
        PRINCIPAL_LOCAL,
        None,
        PROVIDER_COMPATIBLE_FILE,
    )
}

/// The minimal claim authority that `explain_task` and `claim_next`
/// consume (HDB-113 / R2-DT-12).
///
/// This is deliberately not a universal claim port: it carries only
/// what the explain and next-claim paths actually read or attempt —
/// the current record of one scope, one claim attempt, and the
/// declared provider identity and scope visibility. Renew, release,
/// mutation confirmation and quarantine reconciliation are not part
/// of it; they stay where they already live (the file store through
/// [`ConfirmedReservation`], and the hosted journal service), so no
/// second reservation mechanism or operation identity appears here.
///
/// Authority does not change behind this seam: the same holder wins,
/// the same monotonic generation fences older tokens, and the same
/// pure core decisions (`decide_claim` and friends) decide outcomes
/// in every implementation. What differs between implementations is
/// only the reach of the authority, declared by
/// [`Self::scope_visibility`]: the local file authority is `local`
/// (this checkout only) or `shared-clone` (sibling worktrees of one
/// clone contend for one reservation, DT-11/QA2), while the hosted
/// SQL authority (`HostedClaimService`) is `shared-service` (one
/// journal authority for every connected clone). The contract suite
/// in `tests/claim_authority_contract.rs` runs the same contention,
/// expiry and stale-generation scenario over the compatible
/// providers and asserts that declared reach per provider.
///
/// Fail-closed contract: [`Self::current`] returns `Err` for any
/// unreadable or corrupt record — an error is never `Ok(None)`, so a
/// read failure can never be read as a free scope. Callers select
/// exactly one authority per operation and propagate its errors;
/// when the selected authority is unavailable (for example the
/// hosted service is down) they never fall back to inventing a
/// local exclusive reservation under a different authority.
///
/// Within one `claim_next` attempt the selection reads may be
/// reused from a single snapshot (HDB-114): at most one initial
/// [`Self::current`] per identity feeds the own-held scan and
/// every eligibility explanation. Reuse never reaches
/// confirmation — [`Self::claim`] remains the conditional
/// decision point that revalidates the live record under the
/// authority's own synchronization, so a holder change between
/// the snapshot read and the claim attempt contends instead of
/// granting a second reservation from stale state.
pub trait ClaimAuthority {
    /// Current record of `scope`, when one exists.
    ///
    /// An unreadable or corrupt record is an `Err`, never an absent
    /// record: the caller must not treat a failed read as free.
    fn current(&self, scope: &str) -> Result<Option<ClaimRecord>, ClaimStoreError>;

    /// Attempts to acquire or renew-by-reclaim the claim described
    /// by `request` under this authority's provider.
    fn claim(&self, request: ClaimRequest) -> Result<ClaimRecord, ClaimStoreError>;

    /// Declared visibility of this authority (`local`,
    /// `shared-clone` or `shared-service`): how far its reservations
    /// reach. Never widened beyond what the backing store enforces.
    fn scope_visibility(&self) -> &'static str;

    /// Provider identifier recorded on claims this authority grants
    /// (`compatible-file` for the local file store).
    fn provider(&self) -> &'static str;
}

impl ClaimAuthority for FileClaimStore {
    fn current(&self, scope: &str) -> Result<Option<ClaimRecord>, ClaimStoreError> {
        FileClaimStore::current(self, scope)
    }

    fn claim(&self, request: ClaimRequest) -> Result<ClaimRecord, ClaimStoreError> {
        FileClaimStore::claim(self, request)
    }

    fn scope_visibility(&self) -> &'static str {
        FileClaimStore::scope_visibility(self)
    }

    fn provider(&self) -> &'static str {
        PROVIDER_COMPATIBLE_FILE
    }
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
    claim_task_with_authority(&store, task, actor, lease_ttl_secs, now_unix)
}

/// [`claim_task`] issued against the selected [`ClaimAuthority`]:
/// the request names the authority's own provider, so a claim can
/// never be minted under a provider the selected authority does not
/// grant. Selection is the caller's; a failed attempt propagates
/// and is never retried against a different authority.
pub fn claim_task_with_authority(
    authority: &dyn ClaimAuthority,
    task: &Task,
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
) -> Result<ClaimRecord, ClaimStoreError> {
    claim_task_with_authority_and_revision(
        authority,
        task,
        actor,
        lease_ttl_secs,
        now_unix,
        task_revision(task),
    )
}

/// [`claim_task_with_authority`] recording a caller-observed
/// revision instead of recomputing one. `claim_next` passes the
/// revision its attempt snapshot already observed for the task,
/// so the file is not read a second time inside the same attempt
/// (HDB-114); the conditional decision inside
/// [`ClaimAuthority::claim`] is unchanged either way.
pub fn claim_task_with_authority_and_revision(
    authority: &dyn ClaimAuthority,
    task: &Task,
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
    observed_revision: Option<String>,
) -> Result<ClaimRecord, ClaimStoreError> {
    authority.claim(ClaimRequest {
        scope: task.id.clone(),
        provider: authority.provider().to_string(),
        principal: local_principal(actor)?,
        lease_ttl_secs,
        now_unix,
        observed_revision,
        delegation: None,
        delegator_may: false,
    })
}

/// [`claim_task`] returning the verified [`ConfirmedReservation`]
/// minted from the durable record: source, task, generation, holder
/// and provider bound together, ready to confirm mutations.
pub fn claim_task_scoped(
    project: &ProjectContext,
    task: &Task,
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
) -> Result<ConfirmedReservation, ClaimStoreError> {
    let record = claim_task(project, task, actor, lease_ttl_secs, now_unix)?;
    ConfirmedReservation::from_record(&SourceScope::from_project(project), &record)
}

/// Renews the lease of `reservation` in its bound source.
///
/// The reservation carries source, task, holder and generation as
/// typed parts (see [`crate::task_claims::present_reservation`] for edge surfaces
/// replaying wire values); a reservation bound to another source
/// refuses here before the store is touched.
pub fn renew_task(
    project: &ProjectContext,
    reservation: &ConfirmedReservation,
    lease_ttl_secs: i64,
    now_unix: i64,
) -> Result<ClaimRecord, ClaimStoreError> {
    reservation.renew(project, lease_ttl_secs, now_unix)
}

/// Releases `reservation` in its bound source, fencing every older
/// token of the scope.
pub fn release_task(
    project: &ProjectContext,
    reservation: &ConfirmedReservation,
) -> Result<ClaimRecord, ClaimStoreError> {
    reservation.release(project)
}
