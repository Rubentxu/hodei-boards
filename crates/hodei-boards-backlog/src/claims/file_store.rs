//! Durable file claim reservations: record persistence, the shared
//! clone location and the reservation operations coordinated under
//! the claim mutex (extracted verbatim from `claims.rs`, HDB-180).
//! The eligibility explanation lives in `super::eligibility`; this
//! module only persists records and runs the confirmation point
//! that fences mutations.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use hodei_boards_core::{
    bind_claim_to_session, check_confirmation_with_session, decide_claim, decide_release,
    decide_renew_with_session, with_unresolved, ClaimError, ClaimRecord, ClaimRequest, ClaimToken,
    WorkSession, PROVIDER_COMPATIBLE_FILE,
};

use super::locking::ClaimMutex;
use super::{io, now_unix, ClaimStoreError};
use crate::locks::{content_record_lock_name, sha256_hex};
use crate::project::{CheckoutIdentity, ProjectContext, ProjectError};

static WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Checkout identity pinned by the session that built this store
/// (HDB-69), revalidated before every mutating operation.
#[derive(Debug, Clone)]
struct CheckoutPin {
    root: PathBuf,
    checkout: CheckoutIdentity,
}

/// Source discriminator of a project's claims inside one clone: the
/// backlog location relative to the Git work-tree root. Sibling
/// worktrees of one clone resolve the same relative location, while
/// distinct projects sharing a clone (a monorepo root and an inner
/// project) resolve different ones, so the same human task ID is
/// reserved per source and task in both cases.
///
/// Public so the claim frontier in `hodei-boards` can bind a
/// reservation to the same source discriminator the store persists
/// under, instead of recomputing (and possibly drifting from) it.
#[must_use]
pub fn claim_source_key(project: &ProjectContext) -> String {
    let joined = |parts: &[&str]| {
        parts
            .iter()
            .filter(|part| !part.is_empty())
            .map(|part| part.replace('\\', "/"))
            .collect::<Vec<_>>()
            .join("/")
    };
    if let Some(worktree_root) = project
        .checkout
        .as_ref()
        .and_then(|checkout| checkout.worktree_root.as_deref())
    {
        if let Ok(relative) = project.backlog_path.strip_prefix(worktree_root) {
            let key = relative.to_string_lossy().replace('\\', "/");
            if !key.is_empty() {
                return key;
            }
        }
        if let Ok(relative) = project.root.strip_prefix(worktree_root) {
            let key = joined(&[
                &relative.to_string_lossy(),
                project.backlog_dir_name.as_str(),
            ]);
            if !key.is_empty() {
                return key;
            }
        }
    }
    if project.backlog_dir_name.is_empty() {
        ".".to_string()
    } else {
        project.backlog_dir_name.clone()
    }
}

/// Shared locks directory of a project's claims, anchored at the
/// clone's common Git directory like the create lock, or `None` when
/// the project carries no Git checkout identity to share through
/// (filesystem-only projects and synthesized contexts).
fn shared_claim_locks_dir(project: &ProjectContext) -> Option<PathBuf> {
    if project.config.filesystem_only == Some(true) {
        return None;
    }
    let common_dir = project.checkout.as_ref()?.common_dir.as_deref()?;
    Some(
        common_dir
            .join("backlog.md")
            .join("locks")
            .join("claims")
            .join(sha256_hex(claim_source_key(project).as_bytes())),
    )
}

/// Claim scope visibility: the reservation governs only this
/// checkout (filesystem-only projects and checkouts without a
/// shared common Git directory). It is never presented as a
/// shared authority (HDB-110).
pub const CLAIM_SCOPE_LOCAL: &str = "local";
/// Claim scope visibility: sibling worktrees of one clone contend
/// for one reservation through the clone's common Git directory.
pub const CLAIM_SCOPE_SHARED_CLONE: &str = "shared-clone";
/// Claim scope visibility: the hosted journal is the single
/// authority shared by every connected clone.
pub const CLAIM_SCOPE_SHARED_SERVICE: &str = "shared-service";
/// Claim scope visibility: no effective provider was composed for
/// the scope, so no authority is claimed at all.
pub const CLAIM_SCOPE_UNKNOWN: &str = "unknown";

/// Declared visibility of the effective local claim provider for a
/// project: `shared-clone` only when the project carries a Git
/// checkout identity with a common directory to share through,
/// `local` otherwise (filesystem-only projects, non-Git checkouts
/// and synthesized contexts).
#[must_use]
pub fn claim_scope_visibility_for_project(project: &ProjectContext) -> &'static str {
    if shared_claim_locks_dir(project).is_some() {
        CLAIM_SCOPE_SHARED_CLONE
    } else {
        CLAIM_SCOPE_LOCAL
    }
}

/// Durable compatible-profile claim store under one backlog directory.
///
/// Records live under the legacy `<backlog>/.locks` directory, or —
/// when built for a project with a pinned Git checkout identity —
/// under the shared clone directory of `shared_claim_locks_dir`,
/// with the legacy directory kept as a read fallback and a
/// best-effort write mirror (HDB-72).
#[derive(Debug, Clone)]
pub struct FileClaimStore {
    backlog_path: PathBuf,
    shared_locks_dir: Option<PathBuf>,
    pin: Option<CheckoutPin>,
}

impl FileClaimStore {
    /// Builds a store for an explicit backlog path. Records stay
    /// under that backlog's own `.locks` directory: no sharing
    /// anchor can be derived from a bare path, so sibling worktrees
    /// must use [`Self::for_project`] to contend with each other.
    #[must_use]
    pub fn new(backlog_path: impl Into<PathBuf>) -> Self {
        Self {
            backlog_path: backlog_path.into(),
            shared_locks_dir: None,
            pin: None,
        }
    }

    /// Builds a store for a project context: shared across the
    /// sibling worktrees of the project's clone when the session
    /// pinned a checkout identity, legacy-local otherwise.
    #[must_use]
    pub fn for_project(project: &ProjectContext) -> Self {
        Self {
            backlog_path: project.backlog_path.clone(),
            shared_locks_dir: shared_claim_locks_dir(project),
            pin: project.checkout.as_ref().map(|checkout| CheckoutPin {
                root: project.root.clone(),
                checkout: checkout.clone(),
            }),
        }
    }

    /// Whether records are kept in a clone-shared directory rather
    /// than only under this checkout's legacy `.locks`.
    fn has_shared_dir(&self) -> bool {
        self.shared_locks_dir.is_some()
    }

    /// Declared visibility of this store's effective provider:
    /// `shared-clone` when records live in the clone's common Git
    /// directory, `local` when they stay under this checkout only.
    #[must_use]
    pub fn scope_visibility(&self) -> &'static str {
        if self.has_shared_dir() {
            CLAIM_SCOPE_SHARED_CLONE
        } else {
            CLAIM_SCOPE_LOCAL
        }
    }

    fn legacy_locks_dir(&self) -> PathBuf {
        self.backlog_path.join(".locks")
    }

    fn locks_dir(&self) -> PathBuf {
        self.shared_locks_dir
            .clone()
            .unwrap_or_else(|| self.legacy_locks_dir())
    }

    /// Revalidates the pinned checkout before a mutation (HDB-69):
    /// a session whose clone, worktree or HEAD attachment changed
    /// since it opened refuses instead of writing its reservation
    /// into a destination it no longer belongs to. Unpinned stores
    /// always pass.
    fn ensure_pinned_checkout_current(&self) -> Result<(), ClaimStoreError> {
        let Some(pin) = &self.pin else {
            return Ok(());
        };
        pin.checkout
            .ensure_current_at(&pin.root)
            .map_err(|error| match error {
                ProjectError::CheckoutChanged { message } => {
                    ClaimStoreError::CheckoutChanged { detail: message }
                }
                other => ClaimStoreError::Io {
                    path: pin.root.display().to_string(),
                    message: other.to_string(),
                },
            })
    }

    fn record_name(scope: &str) -> String {
        content_record_lock_name("claim", scope)
    }

    fn record_path(&self, scope: &str) -> PathBuf {
        self.locks_dir()
            .join(format!("{}.json", Self::record_name(scope)))
    }

    fn legacy_record_path(&self, scope: &str) -> PathBuf {
        self.legacy_locks_dir()
            .join(format!("{}.json", Self::record_name(scope)))
    }

    fn mutex_path(&self, scope: &str) -> PathBuf {
        self.locks_dir()
            .join(format!("{}.mutex", Self::record_name(scope)))
    }

    /// Reads the record stored at one explicit path. A corrupt
    /// record is an IO failure (fail-closed), never a free scope.
    fn read_record_at(path: &Path) -> Result<Option<ClaimRecord>, ClaimStoreError> {
        match fs::read_to_string(path) {
            Ok(content) => serde_json::from_str(&content)
                .map(Some)
                .map_err(|error| io(path, error)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(io(path, error)),
        }
    }

    /// Reads the current record of a scope, when one exists. The
    /// shared record is authoritative; a reservation written before
    /// the shared location existed is still honored from this
    /// checkout's legacy directory when no shared record exists
    /// yet, so upgrading the checkout that wrote it never frees its
    /// live lease or resets its generation. Legacy records are not
    /// converted into global ones: they govern their own checkout
    /// until the first shared write supersedes them.
    /// A corrupt record is an IO failure (fail-closed), never a
    /// free scope.
    pub fn current(&self, scope: &str) -> Result<Option<ClaimRecord>, ClaimStoreError> {
        match Self::read_record_at(&self.record_path(scope))? {
            Some(record) => Ok(Some(record)),
            None if self.has_shared_dir() => Self::read_record_at(&self.legacy_record_path(scope)),
            None => Ok(None),
        }
    }

    /// Last reservation signal persisted for `scope` as Unix
    /// seconds: the modification time of the record file the
    /// current record was read from (shared location first, legacy
    /// fallback, mirroring [`Self::current`]). Claim acquisition,
    /// renewal and release rewrite the record, so the stamp names
    /// the last of those signals the file provider persisted; it
    /// is never derived from the lease expiry. It is a file
    /// stamp, not a liveness signal: any rewrite or touch of the
    /// record file refreshes it, and on a released tombstone it
    /// stamps the release. `None` when no record file exists or
    /// its stamp cannot be read as Unix seconds.
    #[must_use]
    pub fn record_last_signal_unix(&self, scope: &str) -> Option<i64> {
        let path = self.record_path(scope);
        let path = if path.is_file() {
            path
        } else if self.has_shared_dir() {
            self.legacy_record_path(scope)
        } else {
            return None;
        };
        let modified = std::fs::metadata(&path).ok()?.modified().ok()?;
        i64::try_from(
            modified
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_secs(),
        )
        .ok()
    }

    fn write_record_to(&self, record: &ClaimRecord, dir: &Path) -> Result<(), ClaimStoreError> {
        fs::create_dir_all(dir).map_err(|error| io(dir, error))?;
        let path = dir.join(format!("{}.json", Self::record_name(&record.scope)));
        let counter = WRITE_COUNTER.fetch_add(1, Ordering::SeqCst);
        let tmp = dir.join(format!(
            ".{}.{}.{}-{counter}.tmp",
            Self::record_name(&record.scope),
            std::process::id(),
            now_unix()
        ));
        let content = serde_json::to_string_pretty(record).map_err(|error| io(&path, error))?;
        fs::write(&tmp, content).map_err(|error| io(&tmp, error))?;
        fs::rename(&tmp, &path).map_err(|error| {
            let _ = fs::remove_file(&tmp);
            io(&path, error)
        })
    }

    fn write_record(&self, record: &ClaimRecord) -> Result<(), ClaimStoreError> {
        let dir = self.locks_dir();
        self.write_record_to(record, &dir)?;
        if self.has_shared_dir() {
            // Best-effort mirror to this checkout's legacy directory
            // so an older binary sharing this exact checkout still
            // sees the reservation. The shared record stays the
            // authority for every current reader; a mirror failure
            // never turns a committed claim into a reported failure.
            let legacy = self.legacy_locks_dir();
            let _ = self.write_record_to(record, &legacy);
        }
        Ok(())
    }

    /// Acquires or renews a claim under the compatible provider.
    ///
    /// The request principal must be a declared local principal: an
    /// assignee, session or claim reference never substitutes for it,
    /// and a hosted provider request is refused here instead of
    /// creating a second independent reservation.
    pub fn claim(&self, request: ClaimRequest) -> Result<ClaimRecord, ClaimStoreError> {
        self.claim_with_session(request, None)
    }

    /// Acquires or renews a claim, binding it to `session` when one
    /// is presented (HDB-411). The session must be built by the
    /// caller from an authenticated context — never from client
    /// literals — and its executor must be the request principal:
    /// [`bind_claim_to_session`] refuses any other shape before
    /// anything is written, so a mismatched session leaves no
    /// record behind. `None` keeps the legacy unbound shape.
    pub fn claim_with_session(
        &self,
        request: ClaimRequest,
        session: Option<&WorkSession>,
    ) -> Result<ClaimRecord, ClaimStoreError> {
        self.ensure_pinned_checkout_current()?;
        if request.provider != PROVIDER_COMPATIBLE_FILE {
            return Err(ClaimError::ProviderMismatch {
                current_provider: PROVIDER_COMPATIBLE_FILE.to_string(),
                presented_provider: request.provider.clone(),
            }
            .into());
        }
        let _mutex = ClaimMutex::acquire(self.mutex_path(&request.scope), &request.scope)?;
        let existing = self.current(&request.scope)?;
        let decided = decide_claim(existing.as_ref(), &request)?;
        let record = match session {
            Some(session) => bind_claim_to_session(&decided, session, request.now_unix)?,
            None => decided,
        };
        self.write_record(&record)?;
        Ok(record)
    }

    /// Renews the lease of the token's holder without changing its
    /// generation. Legacy entry point: presents no session, so a
    /// session-bound record refuses here (fail-closed) while
    /// unbound legacy records renew exactly as before.
    pub fn renew(
        &self,
        token: &ClaimToken,
        lease_ttl_secs: i64,
        now_unix: i64,
    ) -> Result<ClaimRecord, ClaimStoreError> {
        self.renew_with_session(token, None, lease_ttl_secs, now_unix)
    }

    /// Renews only when the exact session binding still validates
    /// (HDB-411): record, token and `session` must name the same
    /// live session. A refusal writes nothing, so the stored
    /// lease and any local draft stay untouched.
    pub fn renew_with_session(
        &self,
        token: &ClaimToken,
        session: Option<&WorkSession>,
        lease_ttl_secs: i64,
        now_unix: i64,
    ) -> Result<ClaimRecord, ClaimStoreError> {
        self.ensure_pinned_checkout_current()?;
        let _mutex = ClaimMutex::acquire(self.mutex_path(&token.scope), &token.scope)?;
        let existing = self.current(&token.scope)?;
        let record =
            decide_renew_with_session(existing.as_ref(), token, session, lease_ttl_secs, now_unix)?;
        self.write_record(&record)?;
        Ok(record)
    }

    /// Releases a claim, leaving a tombstone generation that fences
    /// every older token. Quarantine, when present, survives release.
    pub fn release(&self, token: &ClaimToken) -> Result<ClaimRecord, ClaimStoreError> {
        self.ensure_pinned_checkout_current()?;
        let _mutex = ClaimMutex::acquire(self.mutex_path(&token.scope), &token.scope)?;
        let existing = self.current(&token.scope)?;
        let record = decide_release(existing.as_ref(), token)?;
        self.write_record(&record)?;
        Ok(record)
    }

    /// Records the unresolved-operation count of a scope from an
    /// explicit reconciliation outcome. This is the only operation
    /// that clears quarantine; neither silence nor lease expiry does.
    pub fn reconcile_unresolved(
        &self,
        scope: &str,
        unresolved_operations: u64,
    ) -> Result<ClaimRecord, ClaimStoreError> {
        self.ensure_pinned_checkout_current()?;
        let _mutex = ClaimMutex::acquire(self.mutex_path(scope), scope)?;
        let Some(existing) = self.current(scope)? else {
            return Err(ClaimError::NotHeld.into());
        };
        let record = with_unresolved(existing, unresolved_operations);
        self.write_record(&record)?;
        Ok(record)
    }

    /// Runs `mutate` only when `token` still confirms at this point:
    /// holder, provider, generation, lease, quarantine and observed
    /// revision are revalidated with the claim mutex held, so a
    /// successor cannot interleave between the check and the mutation
    /// of a cooperating writer. A fenced token never runs the closure.
    pub fn confirm_mutation<T>(
        &self,
        token: &ClaimToken,
        now_unix: i64,
        current_revision: Option<&str>,
        mutate: impl FnOnce() -> T,
    ) -> Result<T, ClaimStoreError> {
        self.confirm_mutation_with_session(token, None, now_unix, current_revision, mutate)
    }

    /// Runs `mutate` only when `token` and the exact bound session
    /// still confirm (HDB-411): the session-aware core check runs
    /// under the claim mutex before the closure, so a revoked,
    /// expired or substituted session never runs it and any local
    /// evidence produced beforehand stays preserved. Unbound
    /// legacy records and tokens confirm exactly as under
    /// [`Self::confirm_mutation`] when no session is presented.
    pub fn confirm_mutation_with_session<T>(
        &self,
        token: &ClaimToken,
        session: Option<&WorkSession>,
        now_unix: i64,
        current_revision: Option<&str>,
        mutate: impl FnOnce() -> T,
    ) -> Result<T, ClaimStoreError> {
        self.ensure_pinned_checkout_current()?;
        let _mutex = ClaimMutex::acquire(self.mutex_path(&token.scope), &token.scope)?;
        let existing = self.current(&token.scope)?;
        check_confirmation_with_session(
            existing.as_ref(),
            token,
            session,
            now_unix,
            current_revision,
        )?;
        Ok(mutate())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claims::file_revision;
    use hodei_boards_core::{ClaimError as CoreClaimError, VerifiedPrincipal, PRINCIPAL_LOCAL};

    fn scratch(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "hodei-claims-{tag}-{}-{}",
            std::process::id(),
            now_unix()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("backlog")).expect("scratch backlog");
        root
    }

    fn local(subject: &str) -> VerifiedPrincipal {
        VerifiedPrincipal {
            subject: subject.to_string(),
            kind: PRINCIPAL_LOCAL.to_string(),
            account: None,
        }
    }

    fn claim_request(subject: &str, now: i64) -> ClaimRequest {
        ClaimRequest {
            scope: "TASK-1".to_string(),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            principal: local(subject),
            lease_ttl_secs: 60,
            now_unix: now,
            observed_revision: None,
            delegation: None,
            delegator_may: false,
        }
    }

    fn shared_store(backlog: PathBuf, shared: PathBuf) -> FileClaimStore {
        FileClaimStore {
            backlog_path: backlog,
            shared_locks_dir: Some(shared),
            pin: None,
        }
    }

    #[test]
    fn file_store_race_succession_and_stale_confirmation() {
        let root = scratch("race");
        let store = FileClaimStore::new(root.join("backlog"));
        let first = store
            .claim(claim_request("alice", 100))
            .expect("alice claims");
        assert_eq!(first.generation, 1);
        let error = store
            .claim(claim_request("bob", 110))
            .expect_err("bob contends with the live lease");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::Contended { .. })
            ),
            "{error:?}"
        );
        let old_token = first.token().expect("token");
        // Successor after expiry; the old token must never confirm.
        let second = store
            .claim(claim_request("bob", 1_000))
            .expect("bob succeeds");
        assert_eq!(second.generation, 2);
        let marker = root.join("mutated.txt");
        let error = store
            .confirm_mutation(&old_token, 1_010, None, || {
                fs::write(&marker, "stale-writer").expect("write");
            })
            .expect_err("stale token is fenced");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::StaleGeneration { .. })
            ),
            "{error:?}"
        );
        assert!(!marker.exists(), "fenced mutation must not run");
        let new_token = second.token().expect("token");
        store
            .confirm_mutation(&new_token, 1_010, None, || {
                fs::write(&marker, "bob").expect("write");
            })
            .expect("current holder confirms");
        assert_eq!(fs::read_to_string(&marker).expect("read"), "bob");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn expired_lease_plus_indeterminate_stays_quarantined_until_reconciled() {
        let root = scratch("quarantine");
        let store = FileClaimStore::new(root.join("backlog"));
        store
            .claim(claim_request("alice", 100))
            .expect("alice claims");
        store
            .reconcile_unresolved("TASK-1", 1)
            .expect("record indeterminate operation");
        let error = store
            .claim(claim_request("bob", 1_000_000))
            .expect_err("expired lease does not free a quarantined scope");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::Quarantined { .. })
            ),
            "{error:?}"
        );
        store
            .reconcile_unresolved("TASK-1", 0)
            .expect("explicit reconciliation clears quarantine");
        let second = store
            .claim(claim_request("bob", 1_000_000))
            .expect("successor after reconciliation");
        assert_eq!(second.generation, 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn external_writer_moving_the_revision_is_detected() {
        let root = scratch("revision");
        let task_file = root.join("backlog").join("TASK-1.md");
        fs::write(&task_file, "v1").expect("seed task file");
        let store = FileClaimStore::new(root.join("backlog"));
        let mut req = claim_request("alice", 100);
        req.observed_revision = file_revision(&task_file);
        let record = store.claim(req).expect("alice claims");
        let token = record.token().expect("token");
        // External writer outside the protocol edits the file.
        fs::write(&task_file, "v2-external").expect("external edit");
        let error = store
            .confirm_mutation(&token, 110, file_revision(&task_file).as_deref(), || {
                fs::write(&task_file, "holder-write").expect("write");
            })
            .expect_err("moved revision fails closed");
        assert!(
            matches!(error, ClaimStoreError::Claim(CoreClaimError::RevisionMoved)),
            "{error:?}"
        );
        assert_eq!(
            fs::read_to_string(&task_file).expect("read"),
            "v2-external",
            "the external edit neither gains fencing nor is overwritten"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn shared_sibling_stores_honor_legacy_record_and_fence_succession() {
        let root = scratch("shared-legacy");
        fs::create_dir_all(root.join("backlog-a")).expect("backlog a");
        fs::create_dir_all(root.join("backlog-b")).expect("backlog b");
        let shared = root.join("clone-shared");
        // Reservation written by a legacy-only store in checkout A.
        let legacy = FileClaimStore::new(root.join("backlog-a"));
        let first = legacy
            .claim(claim_request("alice", 100))
            .expect("legacy alice claims");
        let old_token = first.token().expect("token");
        // The legacy lease governs its own checkout: the upgraded
        // store in A still contends for successors, and its holder
        // renews the same generation there. That first shared write
        // is what the sibling in B then shares.
        let home = shared_store(root.join("backlog-a"), shared.clone());
        let error = home
            .claim(claim_request("bob", 110))
            .expect_err("legacy lease contends at home");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::Contended { .. })
            ),
            "{error:?}"
        );
        let renewed = home
            .renew(&old_token, 60, 110)
            .expect("holder renews her legacy lease at home");
        assert_eq!(renewed.generation, 1);
        let sibling = shared_store(root.join("backlog-b"), shared.clone());
        let error = sibling
            .claim(claim_request("bob", 110))
            .expect_err("shared lease contends in the sibling");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::Contended { .. })
            ),
            "{error:?}"
        );
        // Successor in B after the renewed lease expires.
        let second = sibling
            .claim(claim_request("bob", 1_000))
            .expect("bob succeeds in the sibling");
        assert_eq!(second.generation, 2);
        // From checkout A the old token is fenced for every operation.
        let error = home
            .renew(&old_token, 60, 1_010)
            .expect_err("stale renew is fenced");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::StaleGeneration { .. })
            ),
            "{error:?}"
        );
        let error = home
            .release(&old_token)
            .expect_err("stale release is fenced");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::StaleGeneration { .. })
            ),
            "{error:?}"
        );
        let marker = root.join("mutated.txt");
        let error = home
            .confirm_mutation(&old_token, 1_010, None, || {
                fs::write(&marker, "stale-writer").expect("write");
            })
            .expect_err("stale confirmation is fenced");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::StaleGeneration { .. })
            ),
            "{error:?}"
        );
        assert!(!marker.exists(), "fenced mutation must not run");
        let new_token = second.token().expect("token");
        home.confirm_mutation(&new_token, 1_010, None, || {
            fs::write(&marker, "bob").expect("write");
        })
        .expect("successor confirms");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn independent_shared_dirs_reserve_the_same_scope_independently() {
        let root = scratch("shared-sources");
        let source_a = shared_store(root.join("backlog-a"), root.join("shared-a"));
        let first = source_a
            .claim(claim_request("alice", 100))
            .expect("alice claims in source a");
        assert_eq!(first.generation, 1);
        let source_b = shared_store(root.join("backlog-b"), root.join("shared-b"));
        let second = source_b
            .claim(claim_request("bob", 100))
            .expect("bob claims the same scope in source b");
        assert_eq!(second.generation, 1);
        // Alice's generation-1 token from source A is not bob's
        // property (nor hers) in source B.
        let alice_token = first.token().expect("token");
        let error = source_b
            .renew(&alice_token, 60, 110)
            .expect_err("foreign token must not renew in source b");
        assert!(
            matches!(error, ClaimStoreError::Claim(CoreClaimError::WrongHolder)),
            "{error:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pinned_checkout_change_refuses_claim_before_writing() {
        let root = scratch("pin");
        let repo = root.join("repo");
        fs::create_dir_all(&repo).expect("repo dir");
        let init = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(&repo)
            .output()
            .expect("git init");
        assert!(init.status.success(), "git init failed");
        let mut identity = CheckoutIdentity::capture_at(&repo).expect("capture checkout");
        identity.head_ref = Some("refs/heads/moved".to_string());
        identity.branch = Some("moved".to_string());
        let shared = root.join("shared");
        let store = FileClaimStore {
            backlog_path: repo.join("backlog"),
            shared_locks_dir: Some(shared.clone()),
            pin: Some(CheckoutPin {
                root: repo.clone(),
                checkout: identity,
            }),
        };
        let error = store
            .claim(claim_request("alice", 100))
            .expect_err("changed checkout refuses the claim");
        assert!(
            matches!(error, ClaimStoreError::CheckoutChanged { .. }),
            "{error:?}"
        );
        assert!(
            !shared.exists(),
            "nothing is written for a changed checkout"
        );
        let _ = fs::remove_dir_all(&root);
    }

    fn local_session(
        id: &str,
        subject: &str,
        start: i64,
        expires: i64,
    ) -> hodei_boards_core::WorkSession {
        hodei_boards_core::WorkSession::new(
            id,
            "TASK-1",
            local(subject),
            None,
            start,
            expires,
            PROVIDER_COMPATIBLE_FILE,
        )
        .expect("local session")
    }

    #[test]
    fn record_last_signal_tracks_the_persisted_record_write() {
        // HDB-402: the last-signal stamp is the record file stamp
        // of the last persisted reservation write, and stays None
        // for a scope with no record.
        let root = scratch("last-signal");
        let store = FileClaimStore::new(root.join("backlog"));
        assert_eq!(store.record_last_signal_unix("TASK-1"), None);
        let before = now_unix();
        let req = claim_request("alice", before);
        store.claim(req).expect("claim");
        let signal = store
            .record_last_signal_unix("TASK-1")
            .expect("persisted signal");
        let after = now_unix();
        assert!(
            (before..=after).contains(&signal),
            "signal {signal} outside [{before}, {after}]"
        );
        fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn session_bound_claim_preserves_local_evidence_when_refused() {
        // AC4/AC1: bound at acquisition from the caller's session;
        // renewing and confirming refuse once the session lapses,
        // the mutation closure never runs, the stored lease is
        // untouched and the local draft survives verbatim.
        let root = scratch("session-preserve");
        let store = FileClaimStore::new(root.join("backlog"));
        let sess = local_session("sess-a", "alice", 100, 200);
        let mut req = claim_request("alice", 100);
        req.lease_ttl_secs = 900;
        let record = store
            .claim_with_session(req, Some(&sess))
            .expect("bound claim");
        assert_eq!(record.session_id.as_deref(), Some("sess-a"));
        let token = record.token().expect("token");
        assert_eq!(token.session_id.as_deref(), Some("sess-a"));

        let draft = root.join("local-evidence.txt");
        fs::write(&draft, "work produced during the session").expect("draft");
        let marker = root.join("mutated.txt");

        let error = store
            .renew_with_session(&token, Some(&sess), 900, 300)
            .expect_err("expired session cannot renew");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::Expired { .. })
            ),
            "{error:?}"
        );
        let error = store
            .confirm_mutation_with_session(&token, Some(&sess), 300, None, || {
                fs::write(&marker, "must-not-run").expect("write");
            })
            .expect_err("expired session cannot confirm");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::Expired { .. })
            ),
            "{error:?}"
        );
        assert!(
            !marker.exists(),
            "refused confirmation never runs the mutation"
        );
        assert_eq!(
            fs::read_to_string(&draft).expect("draft"),
            "work produced during the session",
            "local evidence survives the refusal"
        );
        let stored = store.current("TASK-1").expect("current").expect("record");
        assert_eq!(
            stored.lease_expires_at_unix, 1_000,
            "refusals wrote nothing"
        );
        assert_eq!(stored.session_id.as_deref(), Some("sess-a"));

        // Inside the window the same session renews and confirms.
        store
            .renew_with_session(&token, Some(&sess), 900, 150)
            .expect("live session renews");
        store
            .confirm_mutation_with_session(&token, Some(&sess), 150, None, || {
                fs::write(&marker, "confirmed").expect("write");
            })
            .expect("live session confirms");
        assert_eq!(fs::read_to_string(&marker).expect("marker"), "confirmed");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn false_session_or_identity_fails_without_effect() {
        // AC1: a session of another executor, a session-less legacy
        // renewal over a bound record, and a foreign holder token
        // all refuse without running mutations or writing leases.
        let root = scratch("session-false");
        let store = FileClaimStore::new(root.join("backlog"));
        let sess = local_session("sess-a", "alice", 100, 5_000);
        let mut req = claim_request("alice", 100);
        req.lease_ttl_secs = 900;
        let record = store
            .claim_with_session(req, Some(&sess))
            .expect("bound claim");
        let token = record.token().expect("token");
        let marker = root.join("mutated.txt");

        let foreign_sess = local_session("sess-b", "mallory", 100, 5_000);
        let error = store
            .confirm_mutation_with_session(&token, Some(&foreign_sess), 150, None, || {
                fs::write(&marker, "must-not-run").expect("write");
            })
            .expect_err("foreign session refused");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::InvalidInput("session binding"))
            ),
            "{error:?}"
        );
        let error = store
            .renew(&token, 900, 150)
            .expect_err("legacy renewal over a bound record refused");
        assert!(
            matches!(
                error,
                ClaimStoreError::Claim(CoreClaimError::InvalidInput("session binding"))
            ),
            "{error:?}"
        );
        let mallory_token =
            ClaimToken::new("TASK-1", PROVIDER_COMPATIBLE_FILE, &local("mallory"), 1)
                .with_session_id("sess-a");
        let error = store
            .confirm_mutation_with_session(&mallory_token, Some(&sess), 150, None, || {
                fs::write(&marker, "must-not-run").expect("write");
            })
            .expect_err("foreign holder refused");
        assert!(
            matches!(error, ClaimStoreError::Claim(CoreClaimError::WrongHolder)),
            "{error:?}"
        );
        assert!(!marker.exists(), "no refused path ran a mutation");
        let stored = store.current("TASK-1").expect("current").expect("record");
        assert_eq!(stored.lease_expires_at_unix, 1_000, "nothing was written");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn boards_claim_flow_needs_no_git_checkout() {
        // AC4 frontier: claim, renew and confirm run entirely on
        // Boards storage with no Git checkout present, and checking
        // them creates no repository. Boards access therefore
        // neither needs nor grants Git access in this path.
        let root = scratch("no-git");
        assert!(!root.join(".git").exists());
        let store = FileClaimStore::new(root.join("backlog"));
        let record = store
            .claim(claim_request("alice", 100))
            .expect("claim without git");
        let token = record.token().expect("token");
        store.renew(&token, 60, 110).expect("renew without git");
        let marker = root.join("confirmed.txt");
        store
            .confirm_mutation(&token, 120, None, || {
                fs::write(&marker, "boards-only").expect("write");
            })
            .expect("confirm without git");
        assert_eq!(fs::read_to_string(&marker).expect("marker"), "boards-only");
        assert!(
            !root.join(".git").exists(),
            "claim flow created no repository"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
