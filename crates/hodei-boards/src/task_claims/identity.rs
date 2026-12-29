//! Verified claim-frontier identity (HDB-122): source scope,
//! scoped task identifier, fencing generation and the confirmed
//! reservation binding them together.

use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};

use hodei_boards_backlog::claims::{
    claim_scope_visibility_for_project, claim_source_key, ClaimStoreError, FileClaimStore,
    CLAIM_SCOPE_SHARED_CLONE,
};
use hodei_boards_backlog::project::{CheckoutIdentity, ProjectContext};
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{
    ClaimError, ClaimRecord, ClaimToken, FederationModelError, GlobalWorkItemId, VerifiedPrincipal,
    PROVIDER_COMPATIBLE_FILE,
};
use hodei_hrn::Hrn;

use super::authority::local_principal;

/// Maximum length of a visible task identifier at the claim frontier,
/// mirroring the core claim scope cap (`MAX_SCOPE_LEN`).
const MAX_TASK_ID_LEN: usize = 512;

fn check_visible_task_id(task_id: &str) -> Result<(), ClaimStoreError> {
    if task_id.is_empty()
        || task_id.len() > MAX_TASK_ID_LEN
        || task_id.chars().any(char::is_control)
    {
        return Err(ClaimError::InvalidInput("task id").into());
    }
    Ok(())
}

/// Lexical absolute form of `path`: made absolute against the current
/// directory when relative, with `.`/`..` resolved lexically and no
/// symlink resolution. Two opens of one project through different
/// symlink aliases therefore stay distinct sources (fail-closed:
/// never merged), while one opened project keeps one stable form
/// even after its directory moves.
fn absolute_lexical(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut normalized = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// Verified identity of one local backlog source (one project).
///
/// Built only from an opened [`ProjectContext`] by
/// [`SourceScope::from_project`]: the backlog path as opened, the
/// project root, the checkout pinned at open (clone common
/// directory, worktree, HEAD attachment) when the project carries
/// one, and the declared claim-scope visibility. Equality is the
/// source discriminator — for a clone-shared project the common Git
/// directory plus the backlog-relative source key (so sibling
/// worktrees of one clone are the same source and contend for one
/// reservation, independent clones differ, and distinct projects in
/// one clone differ), otherwise the backlog path itself. Two
/// sources exposing the same short task identifier therefore keep
/// distinct identities, and a reservation minted in one source
/// never confirms in the other.
///
/// A local filesystem source carries no registry HRN (no verified
/// account exists to mint one from), so none is invented here;
/// [`ScopedTaskId::global_id`] bridges to the HRN identity
/// ([`GlobalWorkItemId`]) when a caller holds the registry-bound
/// source HRN. See the module documentation for which fields are
/// verified facts and which stay asserted.
#[derive(Debug, Clone)]
pub struct SourceScope {
    discriminator: String,
    backlog_path: PathBuf,
    root: PathBuf,
    checkout: Option<CheckoutIdentity>,
    visibility: &'static str,
}

impl SourceScope {
    /// Binds the source identity of `project` as opened, including
    /// the checkout it pinned at open.
    #[must_use]
    pub fn from_project(project: &ProjectContext) -> Self {
        let backlog_path = absolute_lexical(&project.backlog_path);
        let visibility = claim_scope_visibility_for_project(project);
        let discriminator = if visibility == CLAIM_SCOPE_SHARED_CLONE {
            match project
                .checkout
                .as_ref()
                .and_then(|checkout| checkout.common_dir.as_deref())
            {
                Some(common_dir) => format!(
                    "shared-clone:{}:{}",
                    absolute_lexical(common_dir).display(),
                    claim_source_key(project)
                ),
                None => format!("local:{}", backlog_path.display()),
            }
        } else {
            format!("local:{}", backlog_path.display())
        };
        Self {
            discriminator,
            backlog_path,
            root: absolute_lexical(&project.root),
            checkout: project.checkout.clone(),
            visibility,
        }
    }

    /// Stable source discriminator: the identity two scopes are
    /// compared by. Diagnostics and tests only; it is never emitted
    /// in place of the established JSON fields.
    #[must_use]
    pub fn discriminator(&self) -> &str {
        &self.discriminator
    }

    /// Declared visibility of this source's claim provider (`local`
    /// or `shared-clone`), as the store declares it.
    #[must_use]
    pub const fn visibility(&self) -> &'static str {
        self.visibility
    }

    /// Backlog directory of this source, absolute-lexical as opened.
    #[must_use]
    pub fn backlog_path(&self) -> &Path {
        &self.backlog_path
    }

    /// Project root of this source, absolute-lexical as opened.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Checkout pinned when this source's session opened, when the
    /// project carries one.
    #[must_use]
    pub fn checkout(&self) -> Option<&CheckoutIdentity> {
        self.checkout.as_ref()
    }

    /// Binds the visible identifier of one task of this source.
    ///
    /// The identifier is kept as written (the corpus spelling the
    /// claim store persists as its scope); use [`Self::task`] with a
    /// loaded [`Task`] whenever one is at hand so the spelling is
    /// the canonical corpus one.
    pub fn task_id(&self, task_id: &str) -> Result<ScopedTaskId, ClaimStoreError> {
        check_visible_task_id(task_id)?;
        Ok(ScopedTaskId {
            source: self.clone(),
            task_id: task_id.to_string(),
        })
    }

    /// Binds one loaded task of this source by its corpus identifier.
    pub fn task(&self, task: &Task) -> Result<ScopedTaskId, ClaimStoreError> {
        self.task_id(&task.id)
    }
}

impl PartialEq for SourceScope {
    fn eq(&self, other: &Self) -> bool {
        self.discriminator == other.discriminator
    }
}

impl Eq for SourceScope {}

impl Hash for SourceScope {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.discriminator.hash(state);
    }
}

/// One task's identity at the claim frontier: a visible task
/// identifier qualified by its owning [`SourceScope`].
///
/// The visible identifier alone is only a label inside one source;
/// the same text in another source is a different task. Equality
/// requires both parts, so a scoped task from one source can never
/// stand in for the same-named task of another. Serialization uses
/// [`Self::task_id`] alone, preserving the established `taskId` /
/// `scope` JSON values.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ScopedTaskId {
    source: SourceScope,
    task_id: String,
}

impl ScopedTaskId {
    /// Owning source of this task.
    #[must_use]
    pub fn source(&self) -> &SourceScope {
        &self.source
    }

    /// Visible task identifier as written; the serialization form.
    #[must_use]
    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    /// Bridges to the canonical HRN identity when the owning source
    /// is registry-bound under `source_hrn` (a `BacklogSource` HRN).
    /// A non-source HRN is refused by the core contract; local
    /// sources without a registry HRN simply never call this.
    pub fn global_id(&self, source_hrn: Hrn) -> Result<GlobalWorkItemId, FederationModelError> {
        GlobalWorkItemId::new(source_hrn, self.task_id.clone())
    }
}

impl std::fmt::Display for ScopedTaskId {
    /// The visible identifier only: a source-relative label for
    /// display, never the full identity.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.task_id)
    }
}

/// Fencing generation of one reservation, as a distinct type.
///
/// Generations start at 1 and only increase; `0` is not a generation
/// and construction refuses it. Because this is not a `u64`, a task
/// ordinal, a count or a project number can never be passed where a
/// generation belongs — and vice versa:
///
/// ```compile_fail
/// use hodei_boards::task_claims::{ClaimGeneration, SourceScope};
/// fn needs_generation(generation: ClaimGeneration) {}
/// let source: SourceScope = todo!();
/// needs_generation(source);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ClaimGeneration(u64);

impl ClaimGeneration {
    /// Builds a generation from a presented value, refusing `0`
    /// (no reservation ever holds it) so an absent or zeroed wire
    /// value fails at construction instead of at the store.
    #[must_use]
    pub const fn new(value: u64) -> Option<Self> {
        if value == 0 {
            None
        } else {
            Some(Self(value))
        }
    }

    /// Generation of a durable claim record, when it holds one (a
    /// persisted `0` is corrupt and yields `None`).
    #[must_use]
    pub const fn from_record(record: &ClaimRecord) -> Option<Self> {
        Self::new(record.generation)
    }

    /// Generation number for serialization and store tokens.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl std::fmt::Display for ClaimGeneration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// A claim reservation bound to exactly one source, task, holder,
/// generation and provider — the only value that confirms, renews
/// or releases a local claim.
///
/// Minted verified from a durable [`ClaimRecord`] by
/// [`Self::from_record`] (the path `claim_next` and
/// [`crate::task_claims::claim_task_scoped`] take), or presented asserted by edge
/// surfaces replaying wire values through [`Self::present`] +
/// [`present_reservation`]. Either way, use revalidates: the source
/// scope of the target project must equal the bound source, and the
/// store then re-checks holder, generation, lease, quarantine and
/// observed revision — plus the pinned checkout — before anything
/// is written. A reservation from another source, another task, a
/// stale generation, an expired lease or a different holder never
/// writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmedReservation {
    task: ScopedTaskId,
    generation: ClaimGeneration,
    holder: VerifiedPrincipal,
    provider: String,
}

impl ConfirmedReservation {
    /// Mints the verified binding from a durable claim record of
    /// `source`: the record's scope must name a task of that source,
    /// its provider must be the local compatible provider, and its
    /// holder and generation must be present. Anything else is a
    /// typed refusal, never a guessed binding.
    pub fn from_record(
        source: &SourceScope,
        record: &ClaimRecord,
    ) -> Result<Self, ClaimStoreError> {
        if record.provider != PROVIDER_COMPATIBLE_FILE {
            return Err(ClaimError::InvalidInput("reservation provider").into());
        }
        let task = source.task_id(&record.scope)?;
        let generation =
            ClaimGeneration::from_record(record).ok_or(ClaimError::InvalidInput("generation"))?;
        let subject = record
            .holder_subject
            .clone()
            .ok_or(ClaimError::InvalidInput("holder"))?;
        let kind = record
            .holder_kind
            .clone()
            .ok_or(ClaimError::InvalidInput("holder"))?;
        let holder = VerifiedPrincipal::new(
            subject,
            &kind,
            record.holder_account.clone(),
            &record.provider,
        )?;
        Ok(Self {
            task,
            generation,
            holder,
            provider: record.provider.clone(),
        })
    }

    /// Presents an asserted binding from parts an edge surface
    /// already holds (a scoped task, the declared holder principal,
    /// a generation). The parts are well-typed by construction;
    /// their truth is decided by the store at use (wrong holder,
    /// stale generation, expired lease and wrong source all refuse
    /// without writing).
    #[must_use]
    pub fn present(
        task: ScopedTaskId,
        holder: VerifiedPrincipal,
        generation: ClaimGeneration,
    ) -> Self {
        Self {
            task,
            generation,
            holder,
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        }
    }

    /// Scoped task this reservation holds.
    #[must_use]
    pub fn task(&self) -> &ScopedTaskId {
        &self.task
    }

    /// Visible task identifier held; the serialization form.
    #[must_use]
    pub fn task_id(&self) -> &str {
        &self.task.task_id()
    }

    /// Source this reservation belongs to.
    #[must_use]
    pub fn source(&self) -> &SourceScope {
        self.task.source()
    }

    /// Fencing generation bound by this reservation.
    #[must_use]
    pub const fn generation(&self) -> ClaimGeneration {
        self.generation
    }

    /// Bound holder principal.
    #[must_use]
    pub fn holder(&self) -> &VerifiedPrincipal {
        &self.holder
    }

    /// Effective provider that granted this reservation.
    #[must_use]
    pub fn provider(&self) -> &str {
        &self.provider
    }

    /// Confirmation token derived from the binding. The token's
    /// scope is the visible identifier (the store persists scopes
    /// source-relatively under its own per-source directory); the
    /// source binding lives on this reservation and is enforced
    /// before the token ever reaches the store.
    #[must_use]
    pub fn token(&self) -> ClaimToken {
        ClaimToken::new(
            self.task.task_id().to_string(),
            self.provider.clone(),
            &self.holder,
            self.generation.get(),
        )
    }

    fn ensure_source(&self, project: &ProjectContext) -> Result<(), ClaimStoreError> {
        if SourceScope::from_project(project) != *self.source() {
            return Err(ClaimError::InvalidInput("reservation source").into());
        }
        Ok(())
    }

    /// Runs `mutate` only when this reservation still confirms in
    /// `project`: the bound source must be the project's own source,
    /// and the store revalidates holder, generation, lease,
    /// quarantine, observed revision and the pinned checkout under
    /// the claim mutex before the closure runs. A wrong source, a
    /// moved worktree, an expired lease, a different holder or a
    /// stale generation never runs it.
    pub fn confirm_mutation<T>(
        &self,
        project: &ProjectContext,
        now_unix: i64,
        current_revision: Option<&str>,
        mutate: impl FnOnce() -> T,
    ) -> Result<T, ClaimStoreError> {
        self.ensure_source(project)?;
        let store = FileClaimStore::for_project(project);
        store.confirm_mutation(&self.token(), now_unix, current_revision, mutate)
    }

    /// Renews this reservation's lease in its bound source without
    /// changing its generation.
    pub fn renew(
        &self,
        project: &ProjectContext,
        lease_ttl_secs: i64,
        now_unix: i64,
    ) -> Result<ClaimRecord, ClaimStoreError> {
        self.ensure_source(project)?;
        let store = FileClaimStore::for_project(project);
        store.renew(&self.token(), lease_ttl_secs, now_unix)
    }

    /// Releases this reservation in its bound source, leaving the
    /// tombstone generation that fences every older token.
    pub fn release(&self, project: &ProjectContext) -> Result<ClaimRecord, ClaimStoreError> {
        self.ensure_source(project)?;
        let store = FileClaimStore::for_project(project);
        store.release(&self.token())
    }
}

/// Presents the reservation an edge surface was asked to renew or
/// release: `task` (resolved against `project`'s corpus, so the
/// stored spelling is canonical) bound to `project`'s source, the
/// declared `actor` principal and the presented `generation`.
/// Asserted until the store revalidates it at use; see
/// [`ConfirmedReservation::present`].
pub fn present_reservation(
    project: &ProjectContext,
    task: &Task,
    actor: &str,
    generation: ClaimGeneration,
) -> Result<ConfirmedReservation, ClaimStoreError> {
    let source = SourceScope::from_project(project);
    Ok(ConfirmedReservation::present(
        source.task(task)?,
        local_principal(actor)?,
        generation,
    ))
}
