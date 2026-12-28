//! Local-profile claim use cases shared by CLI, MCP and the local API
//! (HDB-29 / AG-01).
//!
//! Every local surface funnels claim/renew/release/explain through
//! these functions so there is exactly one eligibility implementation
//! per profile. The actor is the declared local principal supplied
//! explicitly by the caller (`--actor`, tool argument, request body);
//! it is never derived from the task assignee, an execution session or
//! a claim reference, and it carries no hosted write authority.
//!
//! # Claim frontier identity (HDB-122)
//!
//! Claim, confirmation, renewal and release cross this module's
//! frontier as typed values, never as loose strings: a
//! [`SourceScope`] identifies one backlog source, a [`ScopedTaskId`]
//! binds a visible task identifier to its source, a
//! [`ClaimGeneration`] is the fencing generation of one reservation,
//! and a [`ConfirmedReservation`] binds source, task, generation,
//! holder and provider into the only value that can confirm a
//! mutation. Project, task and generation are distinct types, so
//! they cannot be swapped by construction; a reservation minted for
//! one source refuses to confirm, renew or release in another, even
//! when both sources expose the same short task identifier, the same
//! actor string and the same generation number. Visible identifiers
//! and generation numbers become plain strings/numbers only in
//! serialization (`taskId`, `generation`, `scope`), where the JSON
//! contract is unchanged.
//!
//! Which frontier fields are verified facts, and which are merely
//! asserted by the caller until the store revalidates them:
//!
//! | Field | Standing at this frontier |
//! | --- | --- |
//! | Source scope (backlog path, clone common directory, source discriminator, checkout pin) | Verified: resolved from the opened [`ProjectContext`] (filesystem resolution plus Git capture at open) and, for pinned checkouts, revalidated by the store before every write, so a moved worktree, a different clone or a changed HEAD refuses instead of writing elsewhere. |
//! | Holder, generation, provider, lease, quarantine in a [`ConfirmedReservation`] minted by [`ConfirmedReservation::from_record`] | Verified: read back from the durable claim record the store wrote under its mutex. |
//! | Observed revision vs. current revision | Verified at confirmation: a moved canonical revision fails closed ([`ClaimError::RevisionMoved`]). |
//! | Actor subject (`--actor`, tool argument, request body) | Asserted: the declared local principal. The local profile has no credential channel, so nothing here authenticates it; authorization is never widened by it. |
//! | Visible task identifier as written in the task file | Asserted label, qualified by its source scope: identical text in two sources names two different tasks. |
//! | Presented holder/generation in [`ConfirmedReservation::present`] (edge surfaces replaying wire values) | Asserted until use: interpreted by the store's renew/release/confirmation decisions, which refuse a wrong holder, a stale generation or an expired lease without writing. |
//! | `now_unix` | Asserted clock reading injected by the caller for determinism; lease and quarantine decisions still fail closed on it. |
//!
//! # Planning views (HDB-115)
//!
//! `why` and `preview_next` over one planning query must explain
//! the same revision: the same impact, eligibility and reasons.
//! A [`PlanningView`] is that one immutable projection — the
//! claim records, task revisions, candidates, ranking and why
//! explanations of a single build, shared by every derivation
//! from the view. Deriving from a view performs no store read,
//! so a claim landing between a `why` and a `preview_next` call
//! on older separate paths can no longer split one query's
//! answers. The view is caller-owned, never a global permission
//! cache: the checked derivations ([`PlanningView::why_checked`],
//! [`PlanningView::preview_checked`]) refuse a changed actor,
//! source, authority (provider or scope visibility), time or
//! corpus fingerprint instead of serving another actor's view,
//! and a fresh build is the only way to see newer state. A view
//! built over a partial corpus declares
//! [`PlanningCoverage::Partial`] with its covered task count
//! instead of looking complete. Sharing the reading projection
//! never becomes authorization: `claim_next` still confirms
//! against the live authority (HDB-114 / DT-12).

use std::cmp::Ordering;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hodei_boards_backlog::claims::{
    claim_scope_visibility_for_project, claim_source_key, eligibility_json, explain_eligibility,
    now_unix, task_revision, AuthorizationVerdict, ClaimLookup, ClaimStoreError, EligibilityInput,
    EligibilityReport, FileClaimStore, CLAIM_SCOPE_SHARED_CLONE,
};
use hodei_boards_backlog::config::priority_options;
use hodei_boards_backlog::project::{CheckoutIdentity, ProjectContext};
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    ClaimError, ClaimRecord, ClaimRequest, ClaimToken, ContextCapsule, FederationModelError,
    GlobalWorkItemId, VerifiedPrincipal, PRINCIPAL_LOCAL, PROVIDER_COMPATIBLE_FILE,
};
use hodei_hrn::Hrn;
use serde_json::{json, Value};

/// Default claim lease when a surface does not state one (one hour).
pub const DEFAULT_CLAIM_TTL_SECS: i64 = 3_600;

/// Opt-in cost counters and phase timings for next-work selection
/// (HDB-111). Instrumentation is off by default: the plain entry
/// points (`explain_task`, `build_next_candidates`,
/// `rank_next_candidates`, `build_why_reports`,
/// `collect_local_candidates`, `preview_next`, `claim_next`) take no
/// instrumentation and never collect, store or emit telemetry. Only
/// the explicit `*_with_instrumentation` variants accumulate into a
/// caller-owned value, so a measurement harness can compare the same
/// selection with and without instrumentation on identical inputs.
///
/// Counting rules, so a later optimisation can be judged against the
/// baseline this type records:
///
/// - Counters increment when the counted operation is attempted, so
///   a failed claim-store read still counts as a read attempt.
/// - Since HDB-114 one `claim_next` attempt (and one collection)
///   reads each identity's claim record and task revision at most
///   once initially: the opening snapshot serves the own-held scan
///   and every eligibility explanation of that attempt. Snapshot
///   hits increment `reused_claim_reads` /
///   `reused_task_revision_reads` instead of the read counters,
///   so reuse is visible rather than hidden. The refined no-work
///   explanation pass after an exhausted claim loop is an
///   identified revalidation: its reads increment
///   `revalidation_claim_reads` /
///   `revalidation_task_revision_reads`, never the initial-read
///   counters. Confirmation inside `ClaimAuthority::claim` always
///   revalidates under the authority's own mutex (counted as a
///   claim attempt, not as an initial read); a reused snapshot
///   never confirms by itself.
/// - Durations accumulate when the timed phase completes; a phase
///   that fails before completing adds no duration.
/// - Phase durations nest where the calls nest (`collect_duration`
///   contains the explain and build phases, `why_duration` contains
///   its internal ranking in the standalone why builder,
///   `explain_duration` contains the claim read, the revision read
///   and the pure eligibility computation). They are reported side
///   by side, never summed naively.
/// - Since HDB-115 `preview_next` and a [`PlanningView`] build
///   derive the ranking and the why explanations once from the
///   same candidates, without cloning the candidate set: the
///   shared ranking counts its comparisons once (in
///   `rank_comparisons` / `rank_duration`, not again inside the
///   why phase), and derivations from an already-built view
///   perform no reads and count nothing.
/// - `eligibility_duration` times the pure computation inside the
///   backlog crate (dependency resolution and dependents impact).
///   Comparisons performed inside that crate are not counted here;
///   only comparisons made by this module are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NextInstrumentation {
    /// Eligibility explanations attempted through `explain_task`.
    pub explain_calls: u64,
    /// Claim-store reads (`current`) attempted on the explain path
    /// at collection snapshot build. An explanation served from
    /// the attempt snapshot performs no read and counts under
    /// `reused_claim_reads` instead.
    pub claim_reads: u64,
    /// Claim-store reads attempted by the opening snapshot scan
    /// of `claim_next`, which both locates the actor's own held
    /// reservation and feeds that attempt's eligibility
    /// explanations (HDB-114); each identity is read once there.
    pub own_claim_reads: u64,
    /// Task-revision computations attempted while building an
    /// attempt snapshot (explain path or opening scan); each
    /// reads and hashes the task file when the task carries a
    /// file path. An explanation served from the snapshot counts
    /// under `reused_task_revision_reads` instead.
    pub task_revision_calls: u64,
    /// Explanations served from the attempt snapshot without a
    /// new claim-store read (HDB-114 reuse hits).
    pub reused_claim_reads: u64,
    /// Explanations served from the attempt snapshot without a
    /// new task-revision computation (HDB-114 reuse hits).
    pub reused_task_revision_reads: u64,
    /// Claim-store reads attempted by the identified revalidation
    /// pass that refreshes no-work explanations after the claim
    /// loop is exhausted (HDB-114). These are deliberate second
    /// reads, labelled as revalidation rather than initial reads.
    pub revalidation_claim_reads: u64,
    /// Task-revision computations attempted by that revalidation
    /// pass (HDB-114).
    pub revalidation_task_revision_reads: u64,
    /// Identifier comparisons attempted while crossing tasks with
    /// eligibility reports in `build_next_candidates`. Since HDB-112
    /// the crossing indexes the reports once (see
    /// `build_next_candidates_core`), so this counts only the
    /// `task_ids_equal` confirmations against indexed candidates —
    /// one per candidate bucket entry actually checked, never a
    /// linear scan per task. Index-build key computation and hash
    /// inserts are not comparisons and are not counted here; they
    /// are inside `build_candidates_duration`.
    pub report_cross_comparisons: u64,
    /// Candidates assembled by `build_next_candidates`.
    pub candidates_built: u64,
    /// Candidate comparisons attempted while sorting in
    /// `rank_next_candidates`, including rankings performed inside
    /// `build_why_reports`.
    pub rank_comparisons: u64,
    /// Candidate comparisons attempted by the ordering sort of
    /// `build_why_reports` itself.
    pub why_sort_comparisons: u64,
    /// Candidate visits while locating each eligible candidate's
    /// rank inside `build_why_reports`.
    pub why_rank_scan_visits: u64,
    /// Identifier comparisons attempted while locating authority
    /// tasks or the own-held candidate inside `claim_next`.
    pub authority_lookup_comparisons: u64,
    /// Claim attempts issued by `claim_next`, recovery included.
    pub claim_attempts: u64,
    /// Capsule delivery attempts issued by `claim_next`.
    pub capsule_deliveries: u64,
    /// Time spent in claim-store reads on the explain path.
    pub claim_read_duration: Duration,
    /// Time spent in the opening snapshot scan of `claim_next`,
    /// including its claim-store reads. The snapshot also feeds
    /// the attempt's explanations, so this duration nests those
    /// reads (see the counting rules above).
    pub own_scan_duration: Duration,
    /// Time spent computing task revisions on the explain path.
    pub task_revision_duration: Duration,
    /// Time spent in the pure eligibility computation.
    pub eligibility_duration: Duration,
    /// Total time spent in `explain_task`, sub-phases included.
    pub explain_duration: Duration,
    /// Time spent crossing tasks with reports in
    /// `build_next_candidates`.
    pub build_candidates_duration: Duration,
    /// Time spent filtering and sorting in `rank_next_candidates`.
    pub rank_duration: Duration,
    /// Total time spent in `build_why_reports`, internal ranking
    /// included.
    pub why_duration: Duration,
    /// Total time spent in `collect_local_candidates`.
    pub collect_duration: Duration,
    /// Time spent in claim attempts issued by `claim_next`.
    pub claim_attempt_duration: Duration,
    /// Time spent delivering context capsules after a claim.
    pub capsule_duration: Duration,
}

impl NextInstrumentation {
    /// Total identifier and ordering comparisons counted by this
    /// module: report crossing, ranking, why ordering and authority
    /// lookups.
    #[must_use]
    pub const fn total_comparisons(&self) -> u64 {
        self.report_cross_comparisons
            + self.rank_comparisons
            + self.why_sort_comparisons
            + self.authority_lookup_comparisons
    }

    /// Total physical reads counted by this module: explain-path
    /// claim reads, own-scan claim reads, task-revision
    /// computations and identified revalidation reads. Snapshot
    /// reuse hits (`reused_*`) are not reads and are excluded.
    #[must_use]
    pub const fn total_reads(&self) -> u64 {
        self.claim_reads
            + self.own_claim_reads
            + self.task_revision_calls
            + self.revalidation_claim_reads
            + self.revalidation_task_revision_reads
    }
}

fn measure_start(active: bool) -> Option<Instant> {
    active.then(Instant::now)
}

fn add_elapsed(slot: &mut Duration, started: Option<Instant>) {
    if let Some(started) = started {
        *slot += started.elapsed();
    }
}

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
/// [`claim_task_scoped`] take), or presented asserted by edge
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
/// typed parts (see [`present_reservation`] for edge surfaces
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
    explain_task_with_authority(project, task, visible_tasks, actor, now_unix, &store)
}

/// [`explain_task`] against the selected [`ClaimAuthority`] instead
/// of the project's local file store. The provider and scope
/// visibility in the report are the selected authority's own, and a
/// failed read propagates as an error — never as a free scope and
/// never as a silent retry against the local store.
pub fn explain_task_with_authority(
    project: &ProjectContext,
    task: &Task,
    visible_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    authority: &dyn ClaimAuthority,
) -> Result<EligibilityReport, ClaimStoreError> {
    explain_task_core(
        project,
        task,
        visible_tasks,
        actor,
        now_unix,
        None,
        authority,
        None,
    )
}

/// [`explain_task`] accumulating cost counters and phase timings
/// into `instrumentation`. Selection is identical to the plain
/// variant on identical inputs (HDB-111).
pub fn explain_task_with_instrumentation(
    project: &ProjectContext,
    task: &Task,
    visible_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    instrumentation: &mut NextInstrumentation,
) -> Result<EligibilityReport, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    explain_task_core(
        project,
        task,
        visible_tasks,
        actor,
        now_unix,
        Some(instrumentation),
        &store,
        None,
    )
}

/// Which counter family a snapshot build charges its physical
/// reads to (HDB-114). The opening scan of `claim_next` charges
/// `own_claim_reads`, a collection charges `claim_reads`, and the
/// refreshed no-work pass charges the identified revalidation
/// counters; in every case each identity is read once per build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapshotReadCount {
    OwnScan,
    ExplainPath,
    Revalidation,
}

/// Initial claim-record and task-revision reads of one attempt,
/// keyed by visible task identifier (HDB-114).
///
/// Built once per attempt (or once per collection) in corpus
/// order: the first read error propagates fail-closed, and a
/// repeated identifier in the corpus reuses its entry instead of
/// being read again. The snapshot feeds selection only — the
/// actor's own-held detection and every eligibility explanation
/// of the attempt — never confirmation, which always revalidates
/// inside [`ClaimAuthority::claim`].
struct AttemptSnapshot {
    claims: HashMap<String, Option<ClaimRecord>>,
    revisions: HashMap<String, Option<String>>,
}

impl AttemptSnapshot {
    fn build(
        tasks: &[Task],
        authority: &dyn ClaimAuthority,
        count_as: SnapshotReadCount,
        mut instrumentation: Option<&mut NextInstrumentation>,
    ) -> Result<Self, ClaimStoreError> {
        let mut snapshot = Self {
            claims: HashMap::new(),
            revisions: HashMap::new(),
        };
        for task in tasks {
            if snapshot.claims.contains_key(&task.id) {
                continue;
            }
            let read_started = measure_start(instrumentation.is_some());
            if let Some(instr) = instrumentation.as_deref_mut() {
                match count_as {
                    SnapshotReadCount::OwnScan => instr.own_claim_reads += 1,
                    SnapshotReadCount::ExplainPath => instr.claim_reads += 1,
                    SnapshotReadCount::Revalidation => instr.revalidation_claim_reads += 1,
                }
            }
            let claim_result = authority.current(&task.id);
            if let Some(instr) = instrumentation.as_deref_mut() {
                add_elapsed(&mut instr.claim_read_duration, read_started);
            }
            let claim = claim_result?;
            let revision_started = measure_start(instrumentation.is_some());
            if let Some(instr) = instrumentation.as_deref_mut() {
                match count_as {
                    SnapshotReadCount::OwnScan | SnapshotReadCount::ExplainPath => {
                        instr.task_revision_calls += 1;
                    }
                    SnapshotReadCount::Revalidation => {
                        instr.revalidation_task_revision_reads += 1;
                    }
                }
            }
            let revision = task_revision(task);
            if let Some(instr) = instrumentation.as_deref_mut() {
                add_elapsed(&mut instr.task_revision_duration, revision_started);
            }
            snapshot.claims.insert(task.id.clone(), claim);
            snapshot.revisions.insert(task.id.clone(), revision);
        }
        Ok(snapshot)
    }

    /// Snapshot pair (record, revision) of `task`, when the
    /// snapshot holds this identity.
    fn entry(&self, task: &Task) -> Option<(Option<ClaimRecord>, Option<String>)> {
        Some((
            self.claims.get(&task.id)?.clone(),
            self.revisions.get(&task.id).cloned().unwrap_or_default(),
        ))
    }

    /// Snapshot record lookup by visible identifier.
    fn record(&self, task_id: &str) -> Option<&Option<ClaimRecord>> {
        self.claims.get(task_id)
    }

    /// Snapshot-observed revision of `task` for its claim
    /// attempt. A task outside the snapshot corpus (impossible
    /// inside `claim_next`, whose tasks all come from the
    /// snapshot corpus) falls back to computing it fresh.
    fn observed_revision(&self, task: &Task) -> Option<String> {
        self.revisions
            .get(&task.id)
            .cloned()
            .unwrap_or_else(|| task_revision(task))
    }
}

fn explain_task_core(
    project: &ProjectContext,
    task: &Task,
    visible_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    mut instrumentation: Option<&mut NextInstrumentation>,
    authority: &dyn ClaimAuthority,
    snapshot: Option<&AttemptSnapshot>,
) -> Result<EligibilityReport, ClaimStoreError> {
    let total_started = measure_start(instrumentation.is_some());
    if let Some(instr) = instrumentation.as_deref_mut() {
        instr.explain_calls += 1;
    }
    // A snapshot entry serves both reads without touching the
    // store or the task file again (HDB-114); the miss path is
    // the standalone explain, which reads exactly as before.
    let snapshot_entry = snapshot.and_then(|snapshot| snapshot.entry(task));
    let claim = match &snapshot_entry {
        Some(entry) => {
            if let Some(instr) = instrumentation.as_deref_mut() {
                instr.reused_claim_reads += 1;
            }
            entry.0.clone()
        }
        None => {
            let read_started = measure_start(instrumentation.is_some());
            if let Some(instr) = instrumentation.as_deref_mut() {
                instr.claim_reads += 1;
            }
            let claim_result = authority.current(&task.id);
            if let Some(instr) = instrumentation.as_deref_mut() {
                add_elapsed(&mut instr.claim_read_duration, read_started);
            }
            claim_result?
        }
    };
    let principal = match actor {
        Some(actor) => Some(local_principal(actor)?),
        None => None,
    };
    let current_revision = match &snapshot_entry {
        Some(entry) => {
            if let Some(instr) = instrumentation.as_deref_mut() {
                instr.reused_task_revision_reads += 1;
            }
            entry.1.clone()
        }
        None => {
            let revision_started = measure_start(instrumentation.is_some());
            if let Some(instr) = instrumentation.as_deref_mut() {
                instr.task_revision_calls += 1;
            }
            let computed = task_revision(task);
            if let Some(instr) = instrumentation.as_deref_mut() {
                add_elapsed(&mut instr.task_revision_duration, revision_started);
            }
            computed
        }
    };
    let eligibility_started = measure_start(instrumentation.is_some());
    let report = explain_eligibility(EligibilityInput {
        task,
        visible_tasks,
        config: &project.config,
        claim: ClaimLookup::Known(claim),
        provider: authority.provider().to_string(),
        claim_scope_visibility: authority.scope_visibility().to_string(),
        authorization: AuthorizationVerdict::LocalUnverified,
        requesting_principal: principal,
        now_unix,
        current_revision,
        expose_holder: true,
    });
    if let Some(instr) = instrumentation.as_deref_mut() {
        add_elapsed(&mut instr.eligibility_duration, eligibility_started);
        add_elapsed(&mut instr.explain_duration, total_started);
    }
    Ok(report)
}

/// Current local time for claim surfaces that do not inject one.
#[must_use]
pub fn claim_now() -> i64 {
    now_unix()
}

// --- Coordinated next-work selection (HDB-85 / DIST-AG1) ---
//
// `next` composes the existing eligibility explanation with the
// configured priority order and the dependents impact, and reserves
// at most one task through the existing claim primitives. It creates
// no third reservation mechanism and no second operation identity:
// the local profile reserves through [`claim_task`], the hosted
// profile through `HostedClaimService::claim_operation`.
//
// Delivery eligibility is always decided against the authoritative
// corpus the caller hands in (freshly loaded tasks plus the live
// claim store), never against a readiness index or any other cached
// projection: `isReady` means dependencies resolved, never free, and
// a stale index can never certify that no blocker exists.

/// Configured priority rank mirroring the board order: the first
/// configured option ranks highest (`options.len()`), unknown or
/// absent priorities rank `0`.
#[must_use]
pub fn priority_rank(
    priority: Option<&str>,
    config: &hodei_boards_backlog::config::BacklogConfig,
) -> usize {
    let Some(priority) = priority else {
        return 0;
    };
    let normalized = priority.trim().to_lowercase();
    let options = priority_options(config);
    match options.iter().position(|(_, value)| *value == normalized) {
        Some(index) => options.len() - index,
        None => 0,
    }
}

/// One task considered for next work, with its eligibility report
/// computed against the authoritative visible corpus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextCandidate {
    /// Task identifier as written: a source-relative label with no
    /// write authority. Bind it to its source with
    /// [`NextCandidate::scoped_task_id`] before acting on it.
    pub task_id: String,
    /// Task title.
    pub title: String,
    /// Normalized priority value, when present.
    pub priority: Option<String>,
    /// Configured priority rank (higher is earlier).
    pub priority_rank: usize,
    /// Board ordering ordinal, when present.
    pub ordinal: Option<i64>,
    /// Transitive dependents impact over the visible corpus.
    pub dependents_count: usize,
    /// Shared eligibility report for this task.
    pub eligibility: EligibilityReport,
}

impl NextCandidate {
    /// Ordered, reproducible tie-break keys of this candidate, in
    /// comparison order: eligibility, priority rank, dependents
    /// impact, ordinal and task identifier. Reported verbatim by
    /// `why` so any observer can replay the same ordering.
    #[must_use]
    pub fn tie_break_keys(&self) -> Vec<String> {
        vec![
            format!("eligible={}", self.eligibility.eligible),
            format!("priority-rank={}", self.priority_rank),
            format!("dependents={}", self.dependents_count),
            format!(
                "ordinal={}",
                self.ordinal
                    .map(|ordinal| ordinal.to_string())
                    .unwrap_or_else(|| "-".to_string())
            ),
            format!("task-id={}", self.task_id),
        ]
    }

    /// Binds this candidate's visible identifier to `source`: the
    /// typed task identity the claim frontier acts on. The plain
    /// `task_id` field stays the source-relative label (selection
    /// and explanations carry no write authority); only a
    /// [`ConfirmedReservation`] minted from a confirmed record for
    /// that scoped task can confirm, renew or release.
    pub fn scoped_task_id(&self, source: &SourceScope) -> Result<ScopedTaskId, ClaimStoreError> {
        source.task_id(&self.task_id)
    }
}

/// Builds next-work candidates from tasks and their eligibility
/// reports (matched by shared identifier equality, first report
/// wins). Tasks without a report are skipped instead of guessed.
///
/// The reports are indexed once by canonical identifier keys
/// (HDB-112), so crossing costs one hash lookup per task instead
/// of a linear scan of the reports per task; the selected report
/// per task is exactly the first one the previous linear scan
/// found, duplicates included.
#[must_use]
pub fn build_next_candidates(
    tasks: &[Task],
    reports: &[EligibilityReport],
    config: &hodei_boards_backlog::config::BacklogConfig,
) -> Vec<NextCandidate> {
    build_next_candidates_core(tasks, reports, config, None)
}

/// [`build_next_candidates`] accumulating the report-crossing
/// comparison count and phase timing into `instrumentation`.
/// Selection is identical to the plain variant on identical inputs
/// (HDB-111).
#[must_use]
pub fn build_next_candidates_with_instrumentation(
    tasks: &[Task],
    reports: &[EligibilityReport],
    config: &hodei_boards_backlog::config::BacklogConfig,
    instrumentation: &mut NextInstrumentation,
) -> Vec<NextCandidate> {
    build_next_candidates_core(tasks, reports, config, Some(instrumentation))
}

/// The two hash keys one identifier is filed under, mirroring
/// [`hodei_boards_backlog::task::ReadinessIndex`]: its bare
/// canonical numeric body (`#1.2`) and its fallback normalized
/// form (`$TASK-1`). Those are exactly the two branches of
/// [`task::task_ids_equal`]: identifiers the numeric branch
/// equates share the numeric key, and identifiers only the
/// fallback string branch equates share the fallback key, so an
/// equal report always sits in a bucket the task lookup visits.
fn report_index_keys(task_id: &str, prefix: &str) -> (Option<String>, String) {
    let numeric = task::numeric_body_key(task_id).map(|body| format!("#{body}"));
    let fallback = format!("${}", task::fallback_id_norm(task_id, prefix));
    (numeric, fallback)
}

/// Ascending union of two report-index buckets (each already in
/// report order): every candidate once, earliest report first, so
/// the confirmation walk below meets reports in the same order
/// the previous linear scan did.
fn merge_report_candidates(
    numeric_bucket: Option<&Vec<usize>>,
    fallback_bucket: Option<&Vec<usize>>,
) -> Vec<usize> {
    match (numeric_bucket, fallback_bucket) {
        (None, None) => Vec::new(),
        (Some(bucket), None) => bucket.clone(),
        (None, Some(bucket)) => bucket.clone(),
        (Some(numeric_bucket), Some(fallback_bucket)) => {
            let mut merged = Vec::with_capacity(numeric_bucket.len() + fallback_bucket.len());
            let (mut numeric_at, mut fallback_at) = (0usize, 0usize);
            while numeric_at < numeric_bucket.len() || fallback_at < fallback_bucket.len() {
                let next = match (
                    numeric_bucket.get(numeric_at),
                    fallback_bucket.get(fallback_at),
                ) {
                    (Some(left), Some(right)) => (*left).min(*right),
                    (Some(left), None) => *left,
                    (None, Some(right)) => *right,
                    (None, None) => break,
                };
                if numeric_bucket.get(numeric_at) == Some(&next) {
                    numeric_at += 1;
                }
                if fallback_bucket.get(fallback_at) == Some(&next) {
                    fallback_at += 1;
                }
                if merged.last() != Some(&next) {
                    merged.push(next);
                }
            }
            merged
        }
    }
}

fn build_next_candidates_core(
    tasks: &[Task],
    reports: &[EligibilityReport],
    config: &hodei_boards_backlog::config::BacklogConfig,
    mut instrumentation: Option<&mut NextInstrumentation>,
) -> Vec<NextCandidate> {
    let started = measure_start(instrumentation.is_some());
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    // Index the reports once (HDB-112). Buckets keep every report
    // in slice order — duplicates are never overwritten — and the
    // index is built only from the caller's slices, so it cannot
    // mix in another source's reports or expose a task that is
    // not in `tasks` (DT-11 authority stays with the caller,
    // which passes only its authoritative corpus here).
    let mut by_key: HashMap<String, Vec<usize>> = HashMap::new();
    for (position, report) in reports.iter().enumerate() {
        let (numeric_key, fallback_key) = report_index_keys(&report.task_id, &prefix);
        if let Some(numeric_key) = numeric_key {
            by_key.entry(numeric_key).or_default().push(position);
        }
        by_key.entry(fallback_key).or_default().push(position);
    }
    let mut candidates = Vec::new();
    for task in tasks {
        let (numeric_key, fallback_key) = report_index_keys(&task.id, &prefix);
        let numeric_bucket = numeric_key.as_deref().and_then(|key| by_key.get(key));
        let fallback_bucket = by_key.get(fallback_key.as_str());
        let candidate_positions = merge_report_candidates(numeric_bucket, fallback_bucket);
        // Confirm with the shared equality, earliest candidate
        // first: the winner is the first report the linear scan
        // would have found, and bucket-mates that merely share a
        // key (aliases of a different task) never win.
        let mut matched: Option<&EligibilityReport> = None;
        for position in candidate_positions {
            let report = &reports[position];
            if let Some(instr) = instrumentation.as_deref_mut() {
                instr.report_cross_comparisons += 1;
            }
            if task::task_ids_equal(&report.task_id, &task.id, &prefix) {
                matched = Some(report);
                break;
            }
        }
        let Some(report) = matched else {
            continue;
        };
        candidates.push(NextCandidate {
            task_id: task.id.clone(),
            title: task.title.clone(),
            priority: task.priority.clone(),
            priority_rank: priority_rank(task.priority.as_deref(), config),
            ordinal: task.ordinal,
            dependents_count: report.dependents_count,
            eligibility: report.clone(),
        });
        if let Some(instr) = instrumentation.as_deref_mut() {
            instr.candidates_built += 1;
        }
    }
    if let Some(instr) = instrumentation.as_deref_mut() {
        add_elapsed(&mut instr.build_candidates_duration, started);
    }
    candidates
}

/// Reproducible next-work ordering: priority rank descending,
/// dependents impact descending, ordinal ascending (present before
/// absent, mirroring the board order), then task identifier through
/// the shared identifier comparison with a lexical stabilizer.
#[must_use]
pub fn compare_next_candidates(left: &NextCandidate, right: &NextCandidate) -> Ordering {
    right
        .priority_rank
        .cmp(&left.priority_rank)
        .then_with(|| right.dependents_count.cmp(&left.dependents_count))
        .then_with(|| match (left.ordinal, right.ordinal) {
            (Some(left_ordinal), Some(right_ordinal)) => left_ordinal.cmp(&right_ordinal),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        })
        .then_with(|| task::compare_task_ids(&left.task_id, &right.task_id))
        .then_with(|| left.task_id.cmp(&right.task_id))
        .then_with(|| left.title.cmp(&right.title))
}

/// Keeps only eligible candidates and sorts them into delivery
/// order. Eligibility here is the shared report verdict, already
/// decided against the authoritative corpus and the live claim
/// records; baseline readiness alone never qualifies a candidate.
pub fn rank_next_candidates(candidates: Vec<NextCandidate>) -> Vec<NextCandidate> {
    rank_next_candidates_core(candidates, None)
}

/// [`rank_next_candidates`] accumulating the sorting comparison
/// count and phase timing into `instrumentation`. Selection is
/// identical to the plain variant on identical inputs (HDB-111).
pub fn rank_next_candidates_with_instrumentation(
    candidates: Vec<NextCandidate>,
    instrumentation: &mut NextInstrumentation,
) -> Vec<NextCandidate> {
    rank_next_candidates_core(candidates, Some(instrumentation))
}

fn rank_next_candidates_core(
    candidates: Vec<NextCandidate>,
    mut instrumentation: Option<&mut NextInstrumentation>,
) -> Vec<NextCandidate> {
    let started = measure_start(instrumentation.is_some());
    let mut ranked: Vec<NextCandidate> = candidates
        .into_iter()
        .filter(|candidate| candidate.eligibility.eligible)
        .collect();
    ranked.sort_by(|left, right| {
        if let Some(instr) = instrumentation.as_deref_mut() {
            instr.rank_comparisons += 1;
        }
        compare_next_candidates(left, right)
    });
    if let Some(instr) = instrumentation.as_deref_mut() {
        add_elapsed(&mut instr.rank_duration, started);
    }
    ranked
}

/// Coverage a planning query declares over its corpus (HDB-115).
///
/// The caller declares what it handed in; the view never widens
/// that claim. [`Self::Complete`] is the caller's assertion that
/// the corpus is the whole authoritative visible corpus (the
/// contract of `preview_next` and `why_task`). [`Self::Partial`]
/// declares that the corpus may be a subset, so its explanations
/// and ranking must never be read as covering tasks outside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlanningCoverage {
    /// The corpus is declared to be the whole authoritative
    /// visible corpus of the source.
    Complete,
    /// The corpus may be a subset; only the covered tasks are
    /// explained. Declared on the view, its selections and every
    /// why report derived from it.
    Partial,
}

impl PlanningCoverage {
    /// Whether this coverage claims the whole visible corpus.
    #[must_use]
    pub const fn is_complete(self) -> bool {
        matches!(self, Self::Complete)
    }
}

fn planning_coverage_json(coverage: PlanningCoverage, covered_tasks: usize) -> Value {
    json!({
        "complete": coverage.is_complete(),
        "coveredTasks": covered_tasks,
    })
}

/// Explanation of why one task is, or is not, the next delivered
/// work. Visible blockers are named only when the caller's corpus
/// shows them; hidden or missing dependencies stay counted, never
/// named, exactly as the shared eligibility report decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhyReport {
    /// Task identifier as written.
    pub task_id: String,
    /// Task title.
    pub title: String,
    /// Normalized priority value, when present.
    pub priority: Option<String>,
    /// Configured priority rank (higher is earlier).
    pub priority_rank: usize,
    /// Board ordering ordinal, when present.
    pub ordinal: Option<i64>,
    /// Transitive dependents impact over the visible corpus.
    pub dependents_count: usize,
    /// Whether the task may be delivered now.
    pub eligible: bool,
    /// One-based position among eligible tasks, when eligible.
    pub rank: Option<usize>,
    /// First eligible task in delivery order, when one exists.
    pub selected_next_task_id: Option<String>,
    /// Ordered reproducible tie-break keys of this task.
    pub tie_break_keys: Vec<String>,
    /// Coverage declared by the query that built this report.
    pub coverage: PlanningCoverage,
    /// Tasks the building corpus covered (the declared corpus
    /// size, not a claim about tasks outside it).
    pub covered_tasks: usize,
    /// Shared eligibility report behind this explanation.
    pub eligibility: EligibilityReport,
}

/// Builds one explanation per candidate: eligible tasks first in
/// delivery order, then ineligible tasks in the same reproducible
/// key order, each carrying its rank and the selected next task.
///
/// The pure builder cannot see the universe behind the
/// candidates, so its reports declare
/// [`PlanningCoverage::Partial`] over the candidates received
/// (HDB-115); corpus-backed paths (`why_task`, `preview_next`,
/// `claim_next`, [`PlanningView`]) stamp their declared coverage
/// instead.
#[must_use]
pub fn build_why_reports(candidates: Vec<NextCandidate>) -> Vec<WhyReport> {
    build_why_reports_core(candidates, None)
}

/// [`build_why_reports`] accumulating its sorting comparisons,
/// rank-scan visits and phase timing into `instrumentation`.
/// Selection is identical to the plain variant on identical inputs
/// (HDB-111).
#[must_use]
pub fn build_why_reports_with_instrumentation(
    candidates: Vec<NextCandidate>,
    instrumentation: &mut NextInstrumentation,
) -> Vec<WhyReport> {
    build_why_reports_core(candidates, Some(instrumentation))
}

fn build_why_reports_core(
    candidates: Vec<NextCandidate>,
    instrumentation: Option<&mut NextInstrumentation>,
) -> Vec<WhyReport> {
    // The pure builder cannot know the universe behind the
    // candidates it was handed, so it never claims completeness
    // (HDB-115): callers that built the candidates from an
    // authoritative corpus stamp `Complete` instead.
    let covered_tasks = candidates.len();
    build_why_reports_with_coverage(
        candidates,
        PlanningCoverage::Partial,
        covered_tasks,
        instrumentation,
    )
}

fn build_why_reports_with_coverage(
    candidates: Vec<NextCandidate>,
    coverage: PlanningCoverage,
    covered_tasks: usize,
    mut instrumentation: Option<&mut NextInstrumentation>,
) -> Vec<WhyReport> {
    let started = measure_start(instrumentation.is_some());
    let ranked_task_ids = ranked_eligible_refs(&candidates, instrumentation.as_deref_mut())
        .into_iter()
        .map(|candidate| candidate.task_id.clone())
        .collect::<Vec<String>>();
    let reports = why_reports_from_ranked(
        candidates,
        &ranked_task_ids,
        coverage,
        covered_tasks,
        instrumentation.as_deref_mut(),
    );
    if let Some(instr) = instrumentation.as_deref_mut() {
        add_elapsed(&mut instr.why_duration, started);
    }
    reports
}

/// Eligible candidates in delivery order, as references into
/// `candidates` (HDB-115): sorting references with the shared
/// comparator yields the same order and the same comparison
/// sequence as sorting owned clones, without cloning any
/// eligibility report.
fn ranked_eligible_refs<'a>(
    candidates: &'a [NextCandidate],
    mut instrumentation: Option<&mut NextInstrumentation>,
) -> Vec<&'a NextCandidate> {
    let started = measure_start(instrumentation.is_some());
    let mut eligible: Vec<&NextCandidate> = candidates
        .iter()
        .filter(|candidate| candidate.eligibility.eligible)
        .collect();
    eligible.sort_by(|left, right| {
        if let Some(instr) = instrumentation.as_deref_mut() {
            instr.rank_comparisons += 1;
        }
        compare_next_candidates(left, right)
    });
    if let Some(instr) = instrumentation.as_deref_mut() {
        add_elapsed(&mut instr.rank_duration, started);
    }
    eligible
}

/// Why reports over `candidates` given the already-ranked
/// eligible task identifiers: eligible first in delivery order,
/// ranks located by scanning the ranked identifiers exactly as
/// the previous owned ranking scan did (duplicates share the
/// first matching rank), eligibility reports moved, never cloned.
fn why_reports_from_ranked(
    mut candidates: Vec<NextCandidate>,
    ranked_task_ids: &[String],
    coverage: PlanningCoverage,
    covered_tasks: usize,
    mut instrumentation: Option<&mut NextInstrumentation>,
) -> Vec<WhyReport> {
    let selected_next_task_id = ranked_task_ids.first().cloned();
    candidates.sort_by(|left, right| {
        if let Some(instr) = instrumentation.as_deref_mut() {
            instr.why_sort_comparisons += 1;
        }
        match (left.eligibility.eligible, right.eligibility.eligible) {
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            _ => compare_next_candidates(left, right),
        }
    });
    candidates
        .into_iter()
        .map(|candidate| {
            let mut rank = None;
            if candidate.eligibility.eligible {
                for (index, entry) in ranked_task_ids.iter().enumerate() {
                    if let Some(instr) = instrumentation.as_deref_mut() {
                        instr.why_rank_scan_visits += 1;
                    }
                    if *entry == candidate.task_id {
                        rank = Some(index + 1);
                        break;
                    }
                }
            }
            WhyReport {
                task_id: candidate.task_id.clone(),
                title: candidate.title.clone(),
                priority: candidate.priority.clone(),
                priority_rank: candidate.priority_rank,
                ordinal: candidate.ordinal,
                dependents_count: candidate.dependents_count,
                eligible: candidate.eligibility.eligible,
                rank,
                selected_next_task_id: selected_next_task_id.clone(),
                tie_break_keys: candidate.tie_break_keys(),
                coverage,
                covered_tasks,
                eligibility: candidate.eligibility,
            }
        })
        .collect()
}

/// Derives the ranked eligible set, the selection and the why
/// explanations from one candidate set (HDB-115): the ranking is
/// computed once over references and shared by both outputs, so
/// no candidate set is cloned for ranking and the explanations
/// move the original eligibility reports.
fn derive_ranked_and_why(
    candidates: Vec<NextCandidate>,
    coverage: PlanningCoverage,
    covered_tasks: usize,
    mut instrumentation: Option<&mut NextInstrumentation>,
) -> (Option<NextCandidate>, Vec<NextCandidate>, Vec<WhyReport>) {
    let eligible_refs = ranked_eligible_refs(&candidates, instrumentation.as_deref_mut());
    let ranked_task_ids: Vec<String> = eligible_refs
        .iter()
        .map(|candidate| candidate.task_id.clone())
        .collect();
    let ranked_eligible: Vec<NextCandidate> = eligible_refs.into_iter().cloned().collect();
    let selected = ranked_eligible.first().cloned();
    let why_started = measure_start(instrumentation.is_some());
    let explanations = why_reports_from_ranked(
        candidates,
        &ranked_task_ids,
        coverage,
        covered_tasks,
        instrumentation.as_deref_mut(),
    );
    if let Some(instr) = instrumentation.as_deref_mut() {
        add_elapsed(&mut instr.why_duration, why_started);
    }
    (selected, ranked_eligible, explanations)
}

/// JSON form of one next-work candidate.
#[must_use]
pub fn next_candidate_json(candidate: &NextCandidate) -> Value {
    json!({
        "taskId": candidate.task_id,
        "title": candidate.title,
        "priority": candidate.priority,
        "priorityRank": candidate.priority_rank,
        "ordinal": candidate.ordinal,
        "dependentsCount": candidate.dependents_count,
        "tieBreakKeys": candidate.tie_break_keys(),
        "eligibility": eligibility_json(&candidate.eligibility),
    })
}

/// JSON form of one why explanation.
#[must_use]
pub fn why_report_json(report: &WhyReport) -> Value {
    json!({
        "taskId": report.task_id,
        "title": report.title,
        "priority": report.priority,
        "priorityRank": report.priority_rank,
        "ordinal": report.ordinal,
        "dependentsCount": report.dependents_count,
        "eligible": report.eligible,
        "rank": report.rank,
        "selectedNextTaskId": report.selected_next_task_id,
        "coverage": planning_coverage_json(report.coverage, report.covered_tasks),
        "tieBreakKeys": report.tie_break_keys,
        "eligibility": eligibility_json(&report.eligibility),
    })
}

/// Plain-text form of one why explanation.
#[must_use]
pub fn render_why_plain(report: &WhyReport) -> String {
    let mut out = String::new();
    out.push_str(&format!("Task {} ({})\n", report.task_id, report.title));
    out.push_str(&format!(
        "Eligible: {} rank: {}\n",
        report.eligible,
        report
            .rank
            .map(|rank| rank.to_string())
            .unwrap_or_else(|| "-".to_string())
    ));
    out.push_str(&format!(
        "Selected next: {}\n",
        report.selected_next_task_id.as_deref().unwrap_or("-")
    ));
    if report.coverage.is_complete() {
        out.push_str(&format!(
            "Coverage: complete over {} tasks\n",
            report.covered_tasks
        ));
    } else {
        out.push_str(&format!(
            "Coverage: partial over {} covered tasks (not the whole visible corpus)\n",
            report.covered_tasks
        ));
    }
    out.push_str(&format!(
        "Tie-break: {}\n",
        report.tie_break_keys.join(", ")
    ));
    out.push_str(&format!(
        "Visible blocking dependencies: {}\n",
        if report.eligibility.visible_blocking_dependencies.is_empty() {
            "-".to_string()
        } else {
            report.eligibility.visible_blocking_dependencies.join(", ")
        }
    ));
    out.push_str(&format!(
        "Hidden or missing dependencies: {}\n",
        report.eligibility.hidden_or_missing_dependencies
    ));
    out.push_str(&format!(
        "Reasons: {}\n",
        report.eligibility.reasons.join(", ")
    ));
    out.push_str(&format!(
        "Resume: {}\n",
        report.eligibility.resume_condition
    ));
    out
}

/// Collects local candidates by explaining every task of the
/// authoritative corpus against the live claim store. The corpus
/// must be freshly loaded by the caller; a readiness index or any
/// other cached projection is never consulted here. Each
/// identity's claim record and revision are read once for the
/// collection and reused by its explanation (HDB-114); the
/// snapshot is attempt-local and never confirms a claim.
pub fn collect_local_candidates(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
) -> Result<Vec<NextCandidate>, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    collect_local_candidates_core(
        project,
        authority_tasks,
        actor,
        now_unix,
        None,
        &store,
        None,
        SnapshotReadCount::ExplainPath,
    )
}

/// [`collect_local_candidates`] accumulating explain-path reads,
/// pure eligibility time and report-crossing comparisons into
/// `instrumentation`. Selection is identical to the plain variant
/// on identical inputs (HDB-111).
pub fn collect_local_candidates_with_instrumentation(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    instrumentation: &mut NextInstrumentation,
) -> Result<Vec<NextCandidate>, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    collect_local_candidates_core(
        project,
        authority_tasks,
        actor,
        now_unix,
        Some(instrumentation),
        &store,
        None,
        SnapshotReadCount::ExplainPath,
    )
}

fn collect_local_candidates_core(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    mut instrumentation: Option<&mut NextInstrumentation>,
    authority: &dyn ClaimAuthority,
    snapshot: Option<&AttemptSnapshot>,
    read_count: SnapshotReadCount,
) -> Result<Vec<NextCandidate>, ClaimStoreError> {
    let started = measure_start(instrumentation.is_some());
    // One initial read per identity for the whole collection
    // (HDB-114): a caller-supplied attempt snapshot is reused as
    // is; otherwise this collection builds its own, charging the
    // reads to `read_count` (explain path, or the identified
    // revalidation family for the refreshed no-work pass).
    let owned_snapshot;
    let snapshot = match snapshot {
        Some(snapshot) => snapshot,
        None => {
            owned_snapshot = AttemptSnapshot::build(
                authority_tasks,
                authority,
                read_count,
                instrumentation.as_deref_mut(),
            )?;
            &owned_snapshot
        }
    };
    let mut reports = Vec::with_capacity(authority_tasks.len());
    for task in authority_tasks {
        reports.push(explain_task_core(
            project,
            task,
            authority_tasks,
            actor,
            now_unix,
            instrumentation.as_deref_mut(),
            authority,
            Some(snapshot),
        )?);
    }
    let candidates = build_next_candidates_core(
        authority_tasks,
        &reports,
        &project.config,
        instrumentation.as_deref_mut(),
    );
    if let Some(instr) = instrumentation.as_deref_mut() {
        add_elapsed(&mut instr.collect_duration, started);
    }
    Ok(candidates)
}

/// Explains why `task` is or is not next work, over the
/// authoritative corpus. Ordering inputs (priority, impact,
/// ordinal, identifier) and the selected next task ride along so
/// the tie-break can be replayed by any observer.
///
/// The explanation is derived from one [`PlanningView`] built
/// over `authority_tasks` (HDB-115), so on an unchanged base it
/// coincides with `preview_next` over the same inputs in
/// impact, eligibility and reasons. Callers that need `why` and
/// a preview from the same revision even when the live store
/// moves between the two derivations should build one view and
/// derive both from it instead of calling this standalone form
/// and `preview_next` separately.
pub fn why_task(
    project: &ProjectContext,
    task: &Task,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
) -> Result<WhyReport, ClaimStoreError> {
    let view = PlanningView::build(
        project,
        authority_tasks,
        actor,
        now_unix,
        PlanningCoverage::Complete,
    )?;
    view.why(&task.id)
        .cloned()
        .ok_or_else(|| ClaimStoreError::Claim(ClaimError::InvalidInput("task")))
}

/// Change fingerprint of one planning corpus (HDB-115): the
/// project config plus, per task in corpus order, the fields
/// that move eligibility or ordering and the task-file revision
/// observed for this build. FNV-1a over length-prefixed fields;
/// a change-detection fingerprint, not a security hash. Two
/// builds over an unchanged base fingerprint identically, so a
/// checked derivation can refuse a moved corpus instead of
/// serving explanations computed over another one.
fn planning_corpus_fingerprint(
    project: &ProjectContext,
    authority_tasks: &[Task],
    revision_of: &dyn Fn(&Task) -> Option<String>,
) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    let mut field = |value: &str| {
        mix(&(value.len() as u64).to_le_bytes());
        mix(value.as_bytes());
    };
    field(&format!("{:?}", project.config));
    for task in authority_tasks {
        field(&task.id);
        field(&task.title);
        field(&task.status);
        field(task.priority.as_deref().unwrap_or_default());
        field(
            &task
                .ordinal
                .map(|ordinal| ordinal.to_string())
                .unwrap_or_default(),
        );
        field(if task.archived { "archived" } else { "active" });
        for dependency in &task.dependencies {
            field(dependency);
        }
        field("\u{1f}dependencies-end");
        for assignee in &task.assignee {
            field(assignee);
        }
        field("\u{1f}assignees-end");
        field(revision_of(task).as_deref().unwrap_or_default());
    }
    format!("fnv1a64:{hash:016x}:tasks={}", authority_tasks.len())
}

fn planning_view_mismatch(field: &'static str) -> ClaimStoreError {
    ClaimStoreError::Claim(ClaimError::InvalidInput(field))
}

/// One immutable planning projection (HDB-115): the candidates,
/// ranking and why explanations built once from one snapshot of
/// the claim store over one declared corpus, for one actor, one
/// source, one authority and one instant.
///
/// Every derivation from a view (`why`, `next_selection` and the
/// borrowed accessors) reads the same stored reports, so impact,
/// eligibility and reasons coincide by construction even if the
/// live store moves after the build. Derivation performs no
/// store read and clones nothing on the borrowed paths. The
/// view is caller-owned working state, never a shared cache: it
/// is not stored globally, it carries no permission beyond the
/// actor and authority it was built for, and building a new one
/// is the only way to observe newer state. Use the checked
/// derivations when the caller presents fresh inputs, so a
/// changed actor, source, authority, instant or corpus refuses
/// with a typed error instead of being served this view.
/// Deriving unchecked from the borrowed accessors is the pinned
/// -revision contract itself and is documented as such.
///
/// Coverage is the caller's declaration: [`PlanningCoverage::Complete`]
/// over `covered_tasks` tasks, or [`PlanningCoverage::Partial`]
/// when the corpus may be a subset. A partial view declares
/// itself on the view, on every selection and on every why
/// report derived from it.
///
/// A view never reserves and never confirms: `claim_next` (and
/// the claim frontier behind it) always revalidates against the
/// live authority, so an eligible explanation here can still
/// contend at confirmation time.
#[derive(Debug, Clone)]
pub struct PlanningView {
    inner: Arc<PlanningViewInner>,
}

#[derive(Debug, Clone)]
struct PlanningViewInner {
    source: SourceScope,
    actor: Option<String>,
    now_unix: i64,
    provider: String,
    scope_visibility: String,
    coverage: PlanningCoverage,
    covered_tasks: usize,
    corpus_fingerprint: String,
    task_prefix: String,
    selected: Option<NextCandidate>,
    ranked_eligible: Vec<NextCandidate>,
    explanations: Vec<WhyReport>,
}

impl PlanningView {
    /// Builds the view over `authority_tasks` against the
    /// project's local file claim store, expecting one initial
    /// claim-record and task-revision read per task identity
    /// (the same snapshot discipline as `collect_local_candidates`,
    /// HDB-114). `coverage` is the caller's declaration about
    /// the corpus; see [`PlanningCoverage`].
    pub fn build(
        project: &ProjectContext,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
        coverage: PlanningCoverage,
    ) -> Result<Self, ClaimStoreError> {
        let store = FileClaimStore::for_project(project);
        Self::build_core(
            project,
            authority_tasks,
            actor,
            now_unix,
            coverage,
            None,
            &store,
        )
    }

    /// [`Self::build`] against the selected [`ClaimAuthority`]
    /// instead of the project's local file store. The view
    /// records that authority's declared provider and scope
    /// visibility as its permission identity; a checked
    /// derivation presented with an authority declaring anything
    /// else refuses.
    pub fn build_with_authority(
        project: &ProjectContext,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
        coverage: PlanningCoverage,
        authority: &dyn ClaimAuthority,
    ) -> Result<Self, ClaimStoreError> {
        Self::build_core(
            project,
            authority_tasks,
            actor,
            now_unix,
            coverage,
            None,
            authority,
        )
    }

    fn build_core(
        project: &ProjectContext,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
        coverage: PlanningCoverage,
        mut instrumentation: Option<&mut NextInstrumentation>,
        authority: &dyn ClaimAuthority,
    ) -> Result<Self, ClaimStoreError> {
        // Fail fast on an invalid actor before any store read;
        // the stored actor is the validated principal subject
        // the eligibility explanations were computed with.
        let actor_subject = match actor {
            Some(actor) => Some(local_principal(actor)?.subject),
            None => None,
        };
        let snapshot = AttemptSnapshot::build(
            authority_tasks,
            authority,
            SnapshotReadCount::ExplainPath,
            instrumentation.as_deref_mut(),
        )?;
        let corpus_fingerprint = planning_corpus_fingerprint(project, authority_tasks, &|task| {
            snapshot.revisions.get(&task.id).cloned().flatten()
        });
        let candidates = collect_local_candidates_core(
            project,
            authority_tasks,
            actor,
            now_unix,
            instrumentation.as_deref_mut(),
            authority,
            Some(&snapshot),
            SnapshotReadCount::ExplainPath,
        )?;
        let covered_tasks = authority_tasks.len();
        let (selected, ranked_eligible, explanations) = derive_ranked_and_why(
            candidates,
            coverage,
            covered_tasks,
            instrumentation.as_deref_mut(),
        );
        Ok(Self {
            inner: Arc::new(PlanningViewInner {
                source: SourceScope::from_project(project),
                actor: actor_subject,
                now_unix,
                provider: authority.provider().to_string(),
                scope_visibility: authority.scope_visibility().to_string(),
                coverage,
                covered_tasks,
                corpus_fingerprint,
                task_prefix: project
                    .config
                    .task_prefix
                    .clone()
                    .unwrap_or_else(|| "task".to_string()),
                selected,
                ranked_eligible,
                explanations,
            }),
        })
    }

    /// Source this view was built for.
    #[must_use]
    pub fn source(&self) -> &SourceScope {
        &self.inner.source
    }

    /// Validated actor subject this view was built for, when one
    /// was presented.
    #[must_use]
    pub fn actor(&self) -> Option<&str> {
        self.inner.actor.as_deref()
    }

    /// Instant the view's explanations were computed at.
    #[must_use]
    pub fn now_unix(&self) -> i64 {
        self.inner.now_unix
    }

    /// Provider of the authority this view was built against.
    #[must_use]
    pub fn provider(&self) -> &str {
        &self.inner.provider
    }

    /// Declared scope visibility of the building authority.
    #[must_use]
    pub fn scope_visibility(&self) -> &str {
        &self.inner.scope_visibility
    }

    /// Coverage declared for this view's corpus.
    #[must_use]
    pub fn coverage(&self) -> PlanningCoverage {
        self.inner.coverage
    }

    /// Tasks the building corpus covered.
    #[must_use]
    pub fn covered_tasks(&self) -> usize {
        self.inner.covered_tasks
    }

    /// Whether this view declares complete coverage.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.inner.coverage.is_complete()
    }

    /// Change fingerprint of the corpus this view was built over.
    #[must_use]
    pub fn corpus_fingerprint(&self) -> &str {
        &self.inner.corpus_fingerprint
    }

    /// First eligible candidate of this view, when one exists.
    #[must_use]
    pub fn selected(&self) -> Option<&NextCandidate> {
        self.inner.selected.as_ref()
    }

    /// Every eligible candidate of this view in delivery order.
    #[must_use]
    pub fn ranked_eligible(&self) -> &[NextCandidate] {
        &self.inner.ranked_eligible
    }

    /// Why explanation per covered task, eligible first.
    #[must_use]
    pub fn explanations(&self) -> &[WhyReport] {
        &self.inner.explanations
    }

    /// Why explanation of this view for `task_id`, resolved with
    /// the shared identifier equality of the building project.
    /// Pure lookup over the stored reports: no store access.
    #[must_use]
    pub fn why(&self, task_id: &str) -> Option<&WhyReport> {
        self.inner
            .explanations
            .iter()
            .find(|report| task::task_ids_equal(&report.task_id, task_id, &self.inner.task_prefix))
    }

    /// Owned selection of this view: the ranked eligible set and
    /// the explanations, cloned out of the shared projection.
    #[must_use]
    pub fn next_selection(&self) -> NextSelection {
        NextSelection {
            selected: self.inner.selected.clone(),
            ranked_eligible: self.inner.ranked_eligible.clone(),
            explanations: self.inner.explanations.clone(),
            coverage: self.inner.coverage,
            covered_tasks: self.inner.covered_tasks,
        }
    }

    fn into_next_selection(self) -> NextSelection {
        match Arc::try_unwrap(self.inner) {
            Ok(inner) => NextSelection {
                selected: inner.selected,
                ranked_eligible: inner.ranked_eligible,
                explanations: inner.explanations,
                coverage: inner.coverage,
                covered_tasks: inner.covered_tasks,
            },
            Err(shared) => NextSelection {
                selected: shared.selected.clone(),
                ranked_eligible: shared.ranked_eligible.clone(),
                explanations: shared.explanations.clone(),
                coverage: shared.coverage,
                covered_tasks: shared.covered_tasks,
            },
        }
    }

    /// Refuses when the presented inputs are not the identity
    /// this view was built for. Validation fingerprints the
    /// presented corpus afresh (task-file revisions included)
    /// but never reads the claim store: freshness of the store
    /// is exactly what building a new view is for.
    fn validate(
        &self,
        project: &ProjectContext,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
        provider: &str,
        scope_visibility: &str,
    ) -> Result<(), ClaimStoreError> {
        if SourceScope::from_project(project) != self.inner.source {
            return Err(planning_view_mismatch(
                "planning view source changed; build a new planning view",
            ));
        }
        let presented_actor = match actor {
            Some(actor) => Some(local_principal(actor)?.subject),
            None => None,
        };
        if presented_actor != self.inner.actor {
            return Err(planning_view_mismatch(
                "planning view actor changed; build a new planning view",
            ));
        }
        if provider != self.inner.provider || scope_visibility != self.inner.scope_visibility {
            return Err(planning_view_mismatch(
                "planning view permissions changed; build a new planning view",
            ));
        }
        if now_unix != self.inner.now_unix {
            return Err(planning_view_mismatch(
                "planning view time changed; build a new planning view",
            ));
        }
        let fingerprint =
            planning_corpus_fingerprint(project, authority_tasks, &|task| task_revision(task));
        if fingerprint != self.inner.corpus_fingerprint {
            return Err(planning_view_mismatch(
                "planning view corpus changed; build a new planning view",
            ));
        }
        Ok(())
    }

    fn validate_file(
        &self,
        project: &ProjectContext,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
    ) -> Result<(), ClaimStoreError> {
        let store = FileClaimStore::for_project(project);
        self.validate(
            project,
            authority_tasks,
            actor,
            now_unix,
            PROVIDER_COMPATIBLE_FILE,
            store.scope_visibility(),
        )
    }

    /// [`Self::why`] after refusing any presented input that
    /// differs from this view's identity (actor, source,
    /// permissions, time or corpus). A matching presentation
    /// serves the stored explanation without touching the store.
    pub fn why_checked(
        &self,
        project: &ProjectContext,
        task: &Task,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
    ) -> Result<WhyReport, ClaimStoreError> {
        self.validate_file(project, authority_tasks, actor, now_unix)?;
        self.why(&task.id)
            .cloned()
            .ok_or_else(|| ClaimStoreError::Claim(ClaimError::InvalidInput("task")))
    }

    /// [`Self::why_checked`] presenting `authority` as the
    /// permission identity instead of the local file store.
    pub fn why_checked_with_authority(
        &self,
        project: &ProjectContext,
        task: &Task,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
        authority: &dyn ClaimAuthority,
    ) -> Result<WhyReport, ClaimStoreError> {
        self.validate(
            project,
            authority_tasks,
            actor,
            now_unix,
            authority.provider(),
            authority.scope_visibility(),
        )?;
        self.why(&task.id)
            .cloned()
            .ok_or_else(|| ClaimStoreError::Claim(ClaimError::InvalidInput("task")))
    }

    /// Owned [`NextSelection`] of this view after refusing any
    /// presented input that differs from this view's identity.
    pub fn preview_checked(
        &self,
        project: &ProjectContext,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
    ) -> Result<NextSelection, ClaimStoreError> {
        self.validate_file(project, authority_tasks, actor, now_unix)?;
        Ok(self.next_selection())
    }

    /// [`Self::preview_checked`] presenting `authority` as the
    /// permission identity instead of the local file store.
    pub fn preview_checked_with_authority(
        &self,
        project: &ProjectContext,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
        authority: &dyn ClaimAuthority,
    ) -> Result<NextSelection, ClaimStoreError> {
        self.validate(
            project,
            authority_tasks,
            actor,
            now_unix,
            authority.provider(),
            authority.scope_visibility(),
        )?;
        Ok(self.next_selection())
    }
}

/// Read-only next-work selection: the ranked eligible candidates
/// plus one why explanation per authority task. Selecting never
/// writes a claim; `suggestionDoesNotReserve` stays true.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextSelection {
    /// First eligible candidate, when one exists.
    pub selected: Option<NextCandidate>,
    /// Every eligible candidate in delivery order.
    pub ranked_eligible: Vec<NextCandidate>,
    /// Why explanation per authority task, eligible first.
    pub explanations: Vec<WhyReport>,
    /// Coverage declared by the building query (HDB-115).
    pub coverage: PlanningCoverage,
    /// Tasks the building corpus covered.
    pub covered_tasks: usize,
}

/// Previews the next task without reserving anything, over one
/// [`PlanningView`] built from `authority_tasks` declared
/// [`PlanningCoverage::Complete`] (HDB-115): the selection and
/// its why explanations are derived once from the same snapshot,
/// with no cloned candidate set.
pub fn preview_next(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
) -> Result<NextSelection, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    preview_next_core(project, authority_tasks, actor, now_unix, None, &store)
}

/// [`preview_next`] accumulating every sub-phase count and timing
/// into `instrumentation`. Selection is identical to the plain
/// variant on identical inputs (HDB-111).
pub fn preview_next_with_instrumentation(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    instrumentation: &mut NextInstrumentation,
) -> Result<NextSelection, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    preview_next_core(
        project,
        authority_tasks,
        actor,
        now_unix,
        Some(instrumentation),
        &store,
    )
}

fn preview_next_core(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    instrumentation: Option<&mut NextInstrumentation>,
    authority: &dyn ClaimAuthority,
) -> Result<NextSelection, ClaimStoreError> {
    // One shared immutable projection for the selection and its
    // explanations (HDB-115): no candidate clone for ranking, no
    // second ranking inside the why builder, and the owned
    // selection moves out of the just-built view without cloning.
    let view = PlanningView::build_core(
        project,
        authority_tasks,
        actor,
        now_unix,
        PlanningCoverage::Complete,
        instrumentation,
        authority,
    )?;
    Ok(view.into_next_selection())
}

/// A candidate the claim loop had to skip, with the typed reason
/// in plain words (contention, quarantine, or an adoption that no
/// longer holds the task).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextSkippedCandidate {
    /// Task identifier as written, relative to the source whose
    /// claim loop skipped it. Explanations only: never a handle
    /// that can confirm a mutation.
    pub task_id: String,
    /// Why the claim loop did not reserve this task.
    pub reason: String,
}

/// Outcome of attempting to deliver the context capsule after a
/// reservation confirmed. A failed delivery never releases or
/// replaces the reservation: its record is the recovery handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapsuleDelivery {
    /// The bounded capsule was built for the reserved task.
    Delivered(ContextCapsule),
    /// Building the capsule failed; the confirmed reservation
    /// named here is recovered by re-running the same claim for
    /// the same actor, which returns this task and generation
    /// instead of reserving another one.
    Failed {
        /// Confirmed reservation that stands despite the failure:
        /// source, task, generation and holder bound together.
        reservation: ConfirmedReservation,
        /// Lease expiry as Unix seconds.
        lease_expires_at_unix: i64,
        /// Typed delivery failure in plain words.
        error: String,
    },
}

/// Outcome of reserving the next task for one actor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextClaimOutcome {
    /// Exactly one task was reserved (or the actor's own confirmed
    /// reservation was recovered) and its context delivery was
    /// attempted. `recovered_existing` is true when the actor
    /// already held the reservation and no new claim was minted.
    Claimed {
        /// Confirmed claim record of the reserved task.
        record: ClaimRecord,
        /// Verified reservation minted from `record` for this
        /// call's source: the write-capable handle for the reserved
        /// task (confirm, renew, release). It can never act in
        /// another source, on another task, or at another generation.
        reservation: ConfirmedReservation,
        /// Candidate as selected before the claim attempt.
        candidate: NextCandidate,
        /// Candidates skipped by contention before this one.
        skipped: Vec<NextSkippedCandidate>,
        /// Whether this returned the actor's existing reservation.
        recovered_existing: bool,
        /// Bounded capsule delivery attempt for the reserved task.
        capsule: CapsuleDelivery,
    },
    /// No task could be reserved: every authority task carries a
    /// why explanation and contention skips are listed. The actor
    /// holds no new reservation from this call.
    NoWork {
        /// Why explanation per authority task, eligible first.
        explanations: Vec<WhyReport>,
        /// Candidates skipped by contention during the loop.
        skipped: Vec<NextSkippedCandidate>,
    },
}

fn deliver_capsule(
    project: &ProjectContext,
    reservation: &ConfirmedReservation,
    lease_expires_at_unix: i64,
    capsule_budget: u32,
    now_unix: i64,
) -> CapsuleDelivery {
    let mut params =
        crate::task_context::ContextRequestParams::new(reservation.task_id().to_string(), now_unix);
    params.budget = capsule_budget;
    match crate::task_context::build_local(project, &params) {
        Ok(capsule) => CapsuleDelivery::Delivered(capsule),
        Err(error) => CapsuleDelivery::Failed {
            reservation: reservation.clone(),
            lease_expires_at_unix,
            error: error.to_string(),
        },
    }
}

fn find_authority_task<'a>(
    tasks: &'a [Task],
    task_id: &str,
    prefix: &str,
    mut instrumentation: Option<&mut NextInstrumentation>,
) -> Option<&'a Task> {
    for candidate in tasks {
        if let Some(instr) = instrumentation.as_deref_mut() {
            instr.authority_lookup_comparisons += 1;
        }
        if task::task_ids_equal(task_id, &candidate.id, prefix) {
            return Some(candidate);
        }
    }
    None
}

fn claim_task_counted(
    authority: &dyn ClaimAuthority,
    task: &Task,
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
    observed_revision: Option<String>,
    mut instrumentation: Option<&mut NextInstrumentation>,
) -> Result<ClaimRecord, ClaimStoreError> {
    let started = measure_start(instrumentation.is_some());
    if let Some(instr) = instrumentation.as_deref_mut() {
        instr.claim_attempts += 1;
    }
    let result = claim_task_with_authority_and_revision(
        authority,
        task,
        actor,
        lease_ttl_secs,
        now_unix,
        observed_revision,
    );
    if let Some(instr) = instrumentation.as_deref_mut() {
        add_elapsed(&mut instr.claim_attempt_duration, started);
    }
    result
}

fn deliver_capsule_counted(
    project: &ProjectContext,
    reservation: &ConfirmedReservation,
    lease_expires_at_unix: i64,
    capsule_budget: u32,
    now_unix: i64,
    mut instrumentation: Option<&mut NextInstrumentation>,
) -> CapsuleDelivery {
    let started = measure_start(instrumentation.is_some());
    if let Some(instr) = instrumentation.as_deref_mut() {
        instr.capsule_deliveries += 1;
    }
    let delivery = deliver_capsule(
        project,
        reservation,
        lease_expires_at_unix,
        capsule_budget,
        now_unix,
    );
    if let Some(instr) = instrumentation.as_deref_mut() {
        add_elapsed(&mut instr.capsule_duration, started);
    }
    delivery
}

/// Reserves exactly one task for `actor`: the first ranked eligible
/// candidate whose live claim store still admits the claim.
///
/// Contended or quarantined candidates are skipped with their
/// reason recorded, so two racing agents receive distinct tasks or
/// an explained no-work answer. When the actor already holds an
/// active reservation, that reservation is recovered instead: the
/// same task and generation come back (renewed by reclaim) and no
/// other task is reserved, which is how a failed capsule delivery
/// is retried. If the held task is no longer eligible, the call
/// refuses to reserve a second task and explains why.
///
/// Selection reads are taken once per identity at the start of
/// the attempt (HDB-114): one snapshot feeds the own-held scan,
/// every eligibility explanation and each claim attempt's
/// observed revision. Confirmation stays conditional — every
/// claim attempt revalidates the live record inside the
/// authority, so a holder change after the snapshot read
/// contends and is skipped instead of granting from stale
/// state. Only the explained no-work refresh after an exhausted
/// claim loop reads again, as an identified revalidation.
pub fn claim_next(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
    capsule_budget: u32,
) -> Result<NextClaimOutcome, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    claim_next_with_authority(
        project,
        authority_tasks,
        actor,
        lease_ttl_secs,
        now_unix,
        capsule_budget,
        &store,
    )
}

/// [`claim_next`] reserving through the selected [`ClaimAuthority`]
/// instead of the project's local file store: the own-reservation
/// scan, every eligibility read and every claim attempt go to that
/// one authority. A read or claim failure from it propagates (a
/// contended candidate is still skipped with its reason); the call
/// never falls back to a local file reservation when the selected
/// authority is unavailable.
pub fn claim_next_with_authority(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
    capsule_budget: u32,
    authority: &dyn ClaimAuthority,
) -> Result<NextClaimOutcome, ClaimStoreError> {
    claim_next_core(
        project,
        authority_tasks,
        actor,
        lease_ttl_secs,
        now_unix,
        capsule_budget,
        None,
        authority,
    )
}

/// [`claim_next`] accumulating the own-scan reads, collection
/// sub-phases, authority-lookup comparisons, claim attempts and
/// capsule deliveries into `instrumentation`. Outcome is identical
/// to the plain variant on identical inputs (HDB-111).
pub fn claim_next_with_instrumentation(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
    capsule_budget: u32,
    instrumentation: &mut NextInstrumentation,
) -> Result<NextClaimOutcome, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    claim_next_core(
        project,
        authority_tasks,
        actor,
        lease_ttl_secs,
        now_unix,
        capsule_budget,
        Some(instrumentation),
        &store,
    )
}

fn claim_next_core(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: &str,
    lease_ttl_secs: i64,
    now_unix: i64,
    capsule_budget: u32,
    mut instrumentation: Option<&mut NextInstrumentation>,
    authority: &dyn ClaimAuthority,
) -> Result<NextClaimOutcome, ClaimStoreError> {
    let principal = local_principal(actor)?;
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    // The one source this call may reserve in (HDB-122): every
    // confirmed record below is minted into a reservation bound to
    // it, so the outcome can never act in another source. Pure
    // binding from the opened project; no store read is added.
    let source = SourceScope::from_project(project);
    // One initial read per identity for the whole attempt
    // (HDB-114): this snapshot both locates the actor's own held
    // reservation (first match in corpus order, exactly the
    // previous scan's predicate) and feeds every eligibility
    // explanation below. A read failure propagates fail-closed
    // before any explanation, as the previous scan did.
    let own_scan_started = measure_start(instrumentation.is_some());
    let snapshot = AttemptSnapshot::build(
        authority_tasks,
        authority,
        SnapshotReadCount::OwnScan,
        instrumentation.as_deref_mut(),
    )?;
    let mut own_held: Option<ClaimRecord> = None;
    for task in authority_tasks {
        if let Some(Some(record)) = snapshot.record(&task.id) {
            if record.holder_matches(&principal)
                && record.status == "active"
                && now_unix < record.lease_expires_at_unix
            {
                own_held = Some(record.clone());
                break;
            }
        }
    }
    if let Some(instr) = instrumentation.as_deref_mut() {
        add_elapsed(&mut instr.own_scan_duration, own_scan_started);
    }
    let candidates = collect_local_candidates_core(
        project,
        authority_tasks,
        Some(actor),
        now_unix,
        instrumentation.as_deref_mut(),
        authority,
        Some(&snapshot),
        SnapshotReadCount::ExplainPath,
    )?;
    if let Some(record) = own_held {
        let mut matched_candidate: Option<&NextCandidate> = None;
        for candidate in &candidates {
            if let Some(instr) = instrumentation.as_deref_mut() {
                instr.authority_lookup_comparisons += 1;
            }
            if task::task_ids_equal(&candidate.task_id, &record.scope, &prefix) {
                matched_candidate = Some(candidate);
                break;
            }
        }
        match matched_candidate {
            Some(candidate) if candidate.eligibility.eligible => {
                let task = find_authority_task(
                    authority_tasks,
                    &record.scope,
                    &prefix,
                    instrumentation.as_deref_mut(),
                )
                .ok_or_else(|| ClaimStoreError::Claim(ClaimError::InvalidInput("task")))?;
                let confirmed = claim_task_counted(
                    authority,
                    task,
                    actor,
                    lease_ttl_secs,
                    now_unix,
                    snapshot.observed_revision(task),
                    instrumentation.as_deref_mut(),
                )?;
                let reservation = ConfirmedReservation::from_record(&source, &confirmed)?;
                let capsule = deliver_capsule_counted(
                    project,
                    &reservation,
                    confirmed.lease_expires_at_unix,
                    capsule_budget,
                    now_unix,
                    instrumentation.as_deref_mut(),
                );
                return Ok(NextClaimOutcome::Claimed {
                    record: confirmed,
                    reservation,
                    candidate: candidate.clone(),
                    skipped: Vec::new(),
                    recovered_existing: true,
                    capsule,
                });
            }
            _ => {
                return Ok(NextClaimOutcome::NoWork {
                    explanations: build_why_reports_with_coverage(
                        candidates,
                        PlanningCoverage::Complete,
                        authority_tasks.len(),
                        instrumentation.as_deref_mut(),
                    ),
                    skipped: vec![NextSkippedCandidate {
                        task_id: record.scope.clone(),
                        reason: "actor already holds this reservation, but it is no longer\
                                 eligible; refusing to reserve a second task"
                            .to_string(),
                    }],
                });
            }
        }
    }
    let ranked = rank_next_candidates_core(candidates, instrumentation.as_deref_mut());
    let mut skipped: Vec<NextSkippedCandidate> = Vec::new();
    for candidate in &ranked {
        let Some(task) = find_authority_task(
            authority_tasks,
            &candidate.task_id,
            &prefix,
            instrumentation.as_deref_mut(),
        ) else {
            skipped.push(NextSkippedCandidate {
                task_id: candidate.task_id.clone(),
                reason: "task left the authoritative corpus before the claim".to_string(),
            });
            continue;
        };
        match claim_task_counted(
            authority,
            task,
            actor,
            lease_ttl_secs,
            now_unix,
            snapshot.observed_revision(task),
            instrumentation.as_deref_mut(),
        ) {
            Ok(record) => {
                let reservation = ConfirmedReservation::from_record(&source, &record)?;
                let capsule = deliver_capsule_counted(
                    project,
                    &reservation,
                    record.lease_expires_at_unix,
                    capsule_budget,
                    now_unix,
                    instrumentation.as_deref_mut(),
                );
                return Ok(NextClaimOutcome::Claimed {
                    record,
                    reservation,
                    candidate: candidate.clone(),
                    skipped,
                    recovered_existing: false,
                    capsule,
                });
            }
            Err(ClaimStoreError::Claim(
                error @ (ClaimError::Contended { .. } | ClaimError::Quarantined { .. }),
            )) => {
                skipped.push(NextSkippedCandidate {
                    task_id: candidate.task_id.clone(),
                    reason: error.to_string(),
                });
            }
            Err(error) => return Err(error),
        }
    }
    // Identified revalidation (HDB-114): the claim loop is
    // exhausted, so the no-work explanations are refreshed
    // against live state — a holder that changed mid-attempt
    // must show its new contention, not the snapshot's stale
    // verdict. These second reads charge the revalidation
    // counters, never the initial-read ones.
    let refreshed = collect_local_candidates_core(
        project,
        authority_tasks,
        Some(actor),
        now_unix,
        instrumentation.as_deref_mut(),
        authority,
        None,
        SnapshotReadCount::Revalidation,
    )?;
    Ok(NextClaimOutcome::NoWork {
        explanations: build_why_reports_with_coverage(
            refreshed,
            PlanningCoverage::Complete,
            authority_tasks.len(),
            instrumentation.as_deref_mut(),
        ),
        skipped,
    })
}

/// JSON form of a read-only next selection. `reserved` is always
/// false here: previewing selects, it never reserves.
#[must_use]
pub fn next_selection_json(selection: &NextSelection) -> Value {
    json!({
        "outcome": if selection.selected.is_some() { "suggested" } else { "no-work" },
        "reserved": false,
        "suggestionDoesNotReserve": true,
        "selected": selection.selected.as_ref().map(next_candidate_json),
        "coverage": planning_coverage_json(selection.coverage, selection.covered_tasks),
        "rankedEligible": selection.ranked_eligible.iter().map(next_candidate_json).collect::<Vec<_>>(),
        "explanations": selection.explanations.iter().map(why_report_json).collect::<Vec<_>>(),
    })
}

/// JSON form of a capsule delivery attempt.
#[must_use]
pub fn capsule_delivery_json(delivery: &CapsuleDelivery) -> Value {
    match delivery {
        CapsuleDelivery::Delivered(capsule) => json!({
            "status": "delivered",
            "capsule": serde_json::to_value(capsule).unwrap_or(Value::Null),
        }),
        CapsuleDelivery::Failed {
            reservation,
            lease_expires_at_unix,
            error,
        } => json!({
            "status": "failed",
            "taskId": reservation.task_id(),
            "generation": reservation.generation().get(),
            "holderSubject": reservation.holder().subject,
            "leaseExpiresAtUnix": lease_expires_at_unix,
            "error": error,
            "recovery": "re-run next --claim for the same actor to recover this reservation",
        }),
    }
}

/// JSON form of one skipped candidate.
#[must_use]
pub fn skipped_candidate_json(skipped: &NextSkippedCandidate) -> Value {
    json!({ "taskId": skipped.task_id, "reason": skipped.reason })
}

/// JSON form of a next-claim outcome.
#[must_use]
pub fn next_claim_outcome_json(outcome: &NextClaimOutcome) -> Value {
    match outcome {
        NextClaimOutcome::Claimed {
            record,
            reservation: _,
            candidate,
            skipped,
            recovered_existing,
            capsule,
        } => json!({
            "outcome": "claimed",
            "reserved": true,
            "recoveredExisting": recovered_existing,
            "record": hodei_boards_backlog::claims::claim_record_json(
                record,
                &candidate.eligibility.claim_scope_visibility,
            ),
            "candidate": next_candidate_json(candidate),
            "skipped": skipped.iter().map(skipped_candidate_json).collect::<Vec<_>>(),
            "capsuleDelivery": capsule_delivery_json(capsule),
        }),
        NextClaimOutcome::NoWork {
            explanations,
            skipped,
        } => json!({
            "outcome": "no-work",
            "reserved": false,
            "explanations": explanations.iter().map(why_report_json).collect::<Vec<_>>(),
            "skipped": skipped.iter().map(skipped_candidate_json).collect::<Vec<_>>(),
        }),
    }
}

/// Plain-text form of a next-claim outcome.
#[must_use]
pub fn render_next_claim_plain(outcome: &NextClaimOutcome) -> String {
    match outcome {
        NextClaimOutcome::Claimed {
            record,
            reservation: _,
            candidate,
            skipped,
            recovered_existing,
            capsule,
        } => {
            let mut out = format!(
                "{} {} generation {} holder {} lease expires at {}\n",
                if *recovered_existing {
                    "Recovered"
                } else {
                    "Claimed"
                },
                record.scope,
                record.generation,
                record.holder_subject.as_deref().unwrap_or("-"),
                record.lease_expires_at_unix
            );
            out.push_str(&format!(
                "Tie-break: {}\n",
                candidate.tie_break_keys().join(", ")
            ));
            for entry in skipped {
                out.push_str(&format!("Skipped {}: {}\n", entry.task_id, entry.reason));
            }
            match capsule {
                CapsuleDelivery::Delivered(capsule) => {
                    out.push_str(&crate::task_context::render_plain(capsule));
                }
                CapsuleDelivery::Failed {
                    reservation,
                    lease_expires_at_unix,
                    error,
                } => {
                    out.push_str(&format!(
                        "Capsule delivery failed for {} generation {} holder {} lease expires at {}: {}\n",
                        reservation.task_id(),
                        reservation.generation(),
                        reservation.holder().subject,
                        lease_expires_at_unix,
                        error
                    ));
                    out.push_str(
                        "Recovery: re-run next --claim for the same actor to recover this reservation.\n",
                    );
                }
            }
            out
        }
        NextClaimOutcome::NoWork {
            explanations,
            skipped,
        } => {
            let mut out = String::from("No work available.\n");
            for entry in skipped {
                out.push_str(&format!("Skipped {}: {}\n", entry.task_id, entry.reason));
            }
            for explanation in explanations {
                out.push_str(&render_why_plain(explanation));
                out.push('\n');
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hodei_boards_backlog::config::BacklogConfig;
    use hodei_boards_backlog::project::ConfigLocation;
    use hodei_boards_core::PROVIDER_HOSTED_SQL;

    fn synthesized_project(backlog_path: PathBuf) -> ProjectContext {
        let root = backlog_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"));
        ProjectContext {
            root: root.clone(),
            backlog_dir_name: "backlog".to_string(),
            backlog_path,
            config_path: root.join("backlog/config.yml"),
            config_source: ConfigLocation::Folder,
            config: BacklogConfig::default(),
            config_written: false,
            checkout: None,
        }
    }

    fn record(scope: &str, provider: &str, generation: u64) -> ClaimRecord {
        ClaimRecord {
            scope: scope.to_string(),
            provider: provider.to_string(),
            status: "active".to_string(),
            holder_subject: Some("alice".to_string()),
            holder_kind: Some(PRINCIPAL_LOCAL.to_string()),
            holder_account: None,
            generation,
            lease_expires_at_unix: 4_600,
            observed_revision: None,
            quarantined: false,
            unresolved_operations: 0,
        }
    }

    #[test]
    fn generation_construction_refuses_zero() {
        assert_eq!(ClaimGeneration::new(0), None);
        assert_eq!(ClaimGeneration::new(1).map(|g| g.get()), Some(1));
        assert_eq!(
            ClaimGeneration::from_record(&record("TASK-1", PROVIDER_COMPATIBLE_FILE, 0)),
            None
        );
    }

    #[test]
    fn task_binding_refuses_malformed_visible_ids() {
        let source =
            SourceScope::from_project(&synthesized_project(PathBuf::from("/tmp/src-a/backlog")));
        assert!(matches!(
            source.task_id(""),
            Err(ClaimStoreError::Claim(ClaimError::InvalidInput("task id")))
        ));
        assert!(source.task_id("TASK\n1").is_err());
        assert!(source.task_id(&"x".repeat(513)).is_err());
        assert!(source.task_id("TASK-1").is_ok());
    }

    #[test]
    fn same_short_id_in_two_sources_is_two_tasks() {
        let source_a =
            SourceScope::from_project(&synthesized_project(PathBuf::from("/tmp/src-a/backlog")));
        let source_b =
            SourceScope::from_project(&synthesized_project(PathBuf::from("/tmp/src-b/backlog")));
        let reopened_a =
            SourceScope::from_project(&synthesized_project(PathBuf::from("/tmp/src-a/backlog")));
        assert_eq!(source_a, reopened_a);
        assert_ne!(source_a, source_b);
        let task_a = source_a.task_id("TASK-1").expect("bind in a");
        let task_b = source_b.task_id("TASK-1").expect("bind in b");
        assert_eq!(task_a.task_id(), task_b.task_id(), "same visible label");
        assert_ne!(task_a, task_b, "distinct qualified identity");
    }

    #[test]
    fn reservation_minting_refuses_mismatched_record_parts() {
        let source =
            SourceScope::from_project(&synthesized_project(PathBuf::from("/tmp/src-a/backlog")));
        // Wrong provider: a hosted record never mints a local reservation.
        let hosted = record("TASK-1", PROVIDER_HOSTED_SQL, 1);
        assert!(matches!(
            ConfirmedReservation::from_record(&source, &hosted),
            Err(ClaimStoreError::Claim(ClaimError::InvalidInput(
                "reservation provider"
            )))
        ));
        // Corrupt generation 0.
        let zero = record("TASK-1", PROVIDER_COMPATIBLE_FILE, 0);
        assert!(ConfirmedReservation::from_record(&source, &zero).is_err());
        // Released tombstone shape without a holder cannot mint.
        let mut holderless = record("TASK-1", PROVIDER_COMPATIBLE_FILE, 1);
        holderless.holder_subject = None;
        assert!(ConfirmedReservation::from_record(&source, &holderless).is_err());
        // A sound record mints the bound reservation and its token.
        let sound = record("TASK-1", PROVIDER_COMPATIBLE_FILE, 3);
        let reservation = ConfirmedReservation::from_record(&source, &sound).expect("mint");
        assert_eq!(reservation.task_id(), "TASK-1");
        assert_eq!(reservation.generation().get(), 3);
        assert_eq!(reservation.holder().subject, "alice");
        let token = reservation.token();
        assert_eq!(token.scope, "TASK-1");
        assert_eq!(token.generation, 3);
    }

    #[test]
    fn global_id_bridge_distinguishes_sources_and_refuses_non_sources() {
        use hodei_boards_core::{HRN_BACKLOG_SOURCE_TYPE, HRN_PROJECT_TYPE, HRN_SERVICE};
        let source_a =
            SourceScope::from_project(&synthesized_project(PathBuf::from("/tmp/src-a/backlog")));
        let source_b =
            SourceScope::from_project(&synthesized_project(PathBuf::from("/tmp/src-b/backlog")));
        let task_a = source_a.task_id("TASK-1").expect("bind in a");
        let task_b = source_b.task_id("TASK-1").expect("bind in b");
        let hrn_a = Hrn::new(
            "hodei",
            HRN_SERVICE,
            "global",
            "acme",
            HRN_BACKLOG_SOURCE_TYPE,
            "src-a",
        )
        .expect("source a hrn");
        let hrn_b = Hrn::new(
            "hodei",
            HRN_SERVICE,
            "global",
            "acme",
            HRN_BACKLOG_SOURCE_TYPE,
            "src-b",
        )
        .expect("source b hrn");
        let global_a = task_a.global_id(hrn_a).expect("global a");
        let global_b = task_b.global_id(hrn_b).expect("global b");
        assert_ne!(global_a, global_b);
        assert_eq!(global_a.visible_id(), "TASK-1");
        let project_hrn = Hrn::new(
            "hodei",
            HRN_SERVICE,
            "global",
            "acme",
            HRN_PROJECT_TYPE,
            "src-a",
        )
        .expect("project hrn");
        assert!(
            task_a.global_id(project_hrn).is_err(),
            "a project HRN is not a source"
        );
    }
}
