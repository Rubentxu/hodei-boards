//! HDB-389 paged initial-copy and delta-resume journeys over the
//! sync service: a network cut mid-copy preserves every completed
//! page and resumes by cursor to a clean replica (including
//! tombstones and publishes landing during the copy), a failed or
//! corrupt page is discarded without moving the cursor, an empty
//! download transfers zero documents, an expired cursor is typed
//! apart from an unreachable provider and marks rebuild without
//! advancing, a paged rebuild over a truncated retained window
//! or across a sequence jump refuses to certify the snapshot
//! and keeps the prior replica, and a multi-stream batch
//! preserves completed streams.
//! The remote is a deterministic paged fake at the adapter edge;
//! staging lives in a real SQLite store and no repository file is
//! ever written by a download.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::federation::{FederationError, FetchSourceAdapter, SyncService};
use hodei_boards::hosted::{EffectiveBundle, HostedAuthorizer, PolicyBundleDraft};
use hodei_boards::registry::{RegisterProject, RegisterSource, RegistryService};
use hodei_boards_core::{
    AuthorityMode, BacklogSource, CanonicalLocation, CoverageStatus, FetchPage, ProviderFailure,
    RemoteEvent, SourceCapabilities, SourceId, SourceRevision, SyncCursorKey,
};
use hodei_boards_store::local_project::{LocalProject, LocalProjectParams, NewTask};
use hodei_boards_store::registry::InMemoryRegistryStore;
use hodei_boards_store::sqlite::SqliteOperationStore;
use hodei_boards_store::{SourceProfile, SyncStore};
use hodei_hrn::Hrn;

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestAuthenticator;

fn claims(account: &str, kind: &str, name: &str) -> PrincipalClaims {
    PrincipalClaims::new(
        PrincipalId::new(format!("hrn:hodei:iam:global:{account}:{kind}/{name}")).expect("subject"),
        AccountId::new(account).expect("account"),
    )
    .with_attributes(BTreeMap::new())
}

#[async_trait]
impl PrincipalAuthenticator for TestAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        match credentials {
            Credentials::Bearer(token) if token.as_str() == "alice" => {
                Ok(claims("acme", "User", "alice"))
            }
            _ => Err(AuthenticationError::InvalidCredentials),
        }
    }
}

async fn context_for(token: &str) -> VerifiedContext {
    let principal = verify_principal(&TestAuthenticator, &Credentials::bearer(token))
        .await
        .expect("verified principal");
    VerifiedContext::from_principal(principal)
}

const POLICY_READ: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-b");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-b");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
"#;

fn authorizer() -> Arc<HostedAuthorizer> {
    let bundle: EffectiveBundle = PolicyBundleDraft::new("rev1", None, POLICY_READ)
        .publish()
        .expect("valid bundle");
    Arc::new(HostedAuthorizer::new(bundle))
}

fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "hodei-boards-hdb389-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch");
    dir
}

fn source_hrn_a() -> Hrn {
    Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-a",
    )
    .expect("source hrn a")
}

fn source_hrn_b() -> Hrn {
    Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-b",
    )
    .expect("source hrn b")
}

const REF: &str = "refs/heads/main";

fn rev(n: u64) -> SourceRevision {
    SourceRevision::git_sha(format!("{n:064x}"), "HEAD").expect("revision")
}

fn up(seq: u64, item: &str, content: &str) -> RemoteEvent {
    RemoteEvent::upsert(seq, item, content).expect("upsert")
}

fn tomb(seq: u64, item: &str) -> RemoteEvent {
    RemoteEvent::tombstone(seq, item).expect("tombstone")
}

/// Paged fake remote: each (source, ref) stream serves keyset pages
/// of `page_size` events strictly after the caller's cursor, never
/// inventing or dropping a sequence. Fail and expiry switches are
/// keyed by the exact cursor the service asks with, so a test can
/// cut the network (or expire the retained window) after precisely
/// the pages it wants completed.
struct PagedRemote {
    streams: Mutex<BTreeMap<(String, String), Vec<RemoteEvent>>>,
    page_size: usize,
    fail_at: Mutex<BTreeSet<(String, String, u64)>>,
    expired_at: Mutex<BTreeMap<(String, String, u64), u64>>,
    earliest_at: Mutex<BTreeMap<(String, String), u64>>,
    dropped_at: Mutex<BTreeSet<(String, String, u64)>>,
}

impl PagedRemote {
    fn new(page_size: usize) -> Self {
        Self {
            streams: Mutex::new(BTreeMap::new()),
            page_size,
            fail_at: Mutex::new(BTreeSet::new()),
            expired_at: Mutex::new(BTreeMap::new()),
            earliest_at: Mutex::new(BTreeMap::new()),
            dropped_at: Mutex::new(BTreeSet::new()),
        }
    }

    fn set_stream(&self, source: &Hrn, events: Vec<RemoteEvent>) {
        self.streams
            .lock()
            .expect("streams")
            .insert((source.canonical(), REF.to_string()), events);
    }

    fn publish(&self, source: &Hrn, more: Vec<RemoteEvent>) {
        self.streams
            .lock()
            .expect("streams")
            .entry((source.canonical(), REF.to_string()))
            .or_default()
            .extend(more);
    }

    fn stream_events(&self, source: &Hrn) -> Vec<RemoteEvent> {
        self.streams
            .lock()
            .expect("streams")
            .get(&(source.canonical(), REF.to_string()))
            .cloned()
            .unwrap_or_default()
    }

    fn fail_at(&self, source: &Hrn, after: u64) {
        self.fail_at
            .lock()
            .expect("fail")
            .insert((source.canonical(), REF.to_string(), after));
    }

    fn clear_fail(&self, source: &Hrn, after: u64) {
        self.fail_at
            .lock()
            .expect("fail")
            .remove(&(source.canonical(), REF.to_string(), after));
    }

    fn expire_at(&self, source: &Hrn, after: u64, earliest_available: u64) {
        self.expired_at.lock().expect("expired").insert(
            (source.canonical(), REF.to_string(), after),
            earliest_available,
        );
    }

    fn clear_expired(&self, source: &Hrn, after: u64) {
        self.expired_at.lock().expect("expired").remove(&(
            source.canonical(),
            REF.to_string(),
            after,
        ));
    }

    /// Simulates a retention purge: pages report `earliest` as the
    /// first retained sequence and serve nothing below it, exactly
    /// like the PostgreSQL journal does from cursor zero.
    fn retain_from(&self, source: &Hrn, earliest: u64) {
        self.earliest_at
            .lock()
            .expect("earliest")
            .insert((source.canonical(), REF.to_string()), earliest);
    }

    /// Withholds one sequence from every page while the retained
    /// window still starts at 1, so only the page boundary jumps.
    fn drop_sequence(&self, source: &Hrn, sequence: u64) {
        self.dropped_at.lock().expect("dropped").insert((
            source.canonical(),
            REF.to_string(),
            sequence,
        ));
    }
}

#[async_trait]
impl FetchSourceAdapter for PagedRemote {
    async fn fetch_events(
        &self,
        source: &BacklogSource,
        ref_name: &str,
        after_sequence: u64,
    ) -> Result<FetchPage, ProviderFailure> {
        let key = (
            source.hrn().canonical(),
            ref_name.to_string(),
            after_sequence,
        );
        if let Some(earliest_available) = self.expired_at.lock().expect("expired").get(&key) {
            return Err(ProviderFailure::CursorExpired {
                earliest_available: *earliest_available,
            });
        }
        if self.fail_at.lock().expect("fail").contains(&key) {
            return Err(ProviderFailure::Unavailable);
        }
        let stream = self
            .streams
            .lock()
            .expect("streams")
            .get(&(key.0.clone(), key.1.clone()))
            .cloned()
            .unwrap_or_default();
        let earliest_available = self
            .earliest_at
            .lock()
            .expect("earliest")
            .get(&(key.0.clone(), key.1.clone()))
            .copied()
            .unwrap_or(1);
        let dropped = self.dropped_at.lock().expect("dropped").clone();
        let remaining: Vec<RemoteEvent> = stream
            .into_iter()
            .filter(|e| {
                e.sequence() > after_sequence
                    && e.sequence() >= earliest_available
                    && !dropped.contains(&(key.0.clone(), key.1.clone(), e.sequence()))
            })
            .collect();
        let complete = remaining.len() <= self.page_size;
        let page_events: Vec<RemoteEvent> = remaining.into_iter().take(self.page_size).collect();
        let head = page_events.last().map_or(after_sequence, |e| e.sequence());
        FetchPage::new(
            rev(head),
            None,
            earliest_available,
            page_events,
            complete,
            2_000,
        )
        .map_err(|_| ProviderFailure::Unavailable)
    }
}

async fn registry() -> Arc<RegistryService> {
    let store = Arc::new(InMemoryRegistryStore::new());
    let audit = Arc::new(InMemoryAuditSink::new());
    let service = Arc::new(RegistryService::new(store, audit));
    let alice = context_for("alice").await;
    for (source_id, project_path) in [("src-a", "proj"), ("src-b", "proj-b")] {
        service
            .register_source(
                &alice,
                RegisterSource {
                    source_id: SourceId::new(source_id).expect("source id"),
                    canonical_location: CanonicalLocation::new(&format!(
                        "git+file:///srv/{source_id}#backlog"
                    ))
                    .expect("location"),
                    authority_mode: AuthorityMode::Owner,
                    capabilities: SourceCapabilities::read_write(),
                },
            )
            .expect("register source");
        service
            .register_project(
                &alice,
                RegisterProject {
                    project_path: project_path.to_string(),
                    name: format!("Project {source_id}"),
                    owner_source: SourceId::new(source_id).expect("owner id"),
                    repositories: vec![],
                },
            )
            .expect("register project");
    }
    service
}

fn sync_store(root: &Path) -> Arc<SqliteOperationStore> {
    Arc::new(
        SqliteOperationStore::open_local(&root.join("sync").join("boards.db")).expect("sync store"),
    )
}

fn sync_service(
    registry: Arc<RegistryService>,
    remote: Arc<PagedRemote>,
    store: Arc<SqliteOperationStore>,
) -> Arc<SyncService> {
    Arc::new(SyncService::new(authorizer(), registry, remote, store))
}

fn key_for(source: &Hrn) -> SyncCursorKey {
    SyncCursorKey::new("acme", source.clone(), REF).expect("sync key")
}

async fn staged_seqs(store: &SqliteOperationStore, source: &Hrn) -> Vec<u64> {
    store
        .staged_events(&key_for(source))
        .await
        .expect("staged events")
        .iter()
        .map(RemoteEvent::sequence)
        .collect()
}

/// AC1: cut the network after the first page, publish more during
/// the copy, then resume by pages to a clean replica including the
/// concurrent tombstone. A second run transfers nothing and stages
/// nothing twice.
#[tokio::test]
async fn paged_resume_converges_with_clean_replica_including_concurrent_tombstone() {
    let root = scratch("resume");
    let registry = registry().await;
    let remote = Arc::new(PagedRemote::new(2));
    let store = sync_store(&root);
    let sync = sync_service(registry, remote.clone(), store.clone());
    let alice = context_for("alice").await;
    let a = source_hrn_a();
    remote.set_stream(
        &a,
        vec![
            up(1, "HDB-1", "v1"),
            up(2, "HDB-2", "v1"),
            tomb(3, "HDB-1"),
            up(4, "HDB-3", "v1"),
            up(5, "HDB-2", "v2"),
            up(6, "HDB-4", "v1"),
        ],
    );
    remote.fail_at(&a, 2);
    let cut = sync.fetch_all(&alice, &a, REF, 2_000).await;
    assert!(
        matches!(
            cut,
            Err(FederationError::Provider(ProviderFailure::Unavailable))
        ),
        "cut must surface typed unreachable: {cut:?}"
    );
    let cursor = store
        .load_cursor(&key_for(&a))
        .await
        .expect("cursor after cut")
        .expect("cursor");
    assert_eq!(cursor.sequence(), 2, "completed page stays persisted");
    assert_eq!(staged_seqs(&store, &a).await, vec![1, 2]);

    // Heal the network and publish during the interruption.
    remote.clear_fail(&a, 2);
    remote.publish(&a, vec![up(7, "HDB-5", "v1"), tomb(8, "HDB-3")]);
    let resumed = sync
        .fetch_all(&alice, &a, REF, 2_100)
        .await
        .expect("resume");
    assert_eq!(resumed.applied, 6);
    assert_eq!(resumed.tombstones_applied, 2);
    assert_eq!(resumed.cursor_before, 2);
    assert_eq!(resumed.cursor_after, 8);
    assert_eq!(resumed.coverage, CoverageStatus::Complete);
    assert!(!resumed.needs_rebuild);
    let staged = store.staged_events(&key_for(&a)).await.expect("staged");
    assert_eq!(
        staged,
        remote.stream_events(&a),
        "staged equals the clean remote replica"
    );

    let again = sync
        .fetch_all(&alice, &a, REF, 2_200)
        .await
        .expect("no-op rerun");
    assert!(again.already_up_to_date);
    assert_eq!(again.applied, 0);
    assert_eq!(
        store.staged_events(&key_for(&a)).await.expect("staged"),
        staged
    );
}

/// AC2: a failed/corrupt page is discarded whole. The adapter-edge
/// failure happens before any persist of that page (the HTTP parse
/// corruption path is covered by the native journey), so the
/// cursor and the staged rows stay at the last completed page and
/// the healed rerun converges.
#[tokio::test]
async fn failed_page_discarded_without_moving_cursor_then_healed_rerun_converges() {
    let root = scratch("corrupt");
    let registry = registry().await;
    let remote = Arc::new(PagedRemote::new(2));
    let store = sync_store(&root);
    let sync = sync_service(registry, remote.clone(), store.clone());
    let alice = context_for("alice").await;
    let a = source_hrn_a();
    remote.set_stream(
        &a,
        vec![
            up(1, "HDB-1", "v1"),
            up(2, "HDB-2", "v1"),
            tomb(3, "HDB-1"),
            up(4, "HDB-3", "v1"),
        ],
    );
    remote.fail_at(&a, 2);
    let cut = sync.fetch_all(&alice, &a, REF, 2_000).await;
    assert!(matches!(
        cut,
        Err(FederationError::Provider(ProviderFailure::Unavailable))
    ));
    let cursor = store
        .load_cursor(&key_for(&a))
        .await
        .expect("cursor")
        .expect("cursor");
    assert_eq!(
        cursor.sequence(),
        2,
        "discarded page must not move the cursor"
    );
    assert_eq!(
        staged_seqs(&store, &a).await,
        vec![1, 2],
        "discarded page stages nothing"
    );
    remote.clear_fail(&a, 2);
    let healed = sync
        .fetch_all(&alice, &a, REF, 2_100)
        .await
        .expect("healed rerun");
    assert_eq!(healed.cursor_after, 4);
    assert_eq!(
        store.staged_events(&key_for(&a)).await.expect("staged"),
        remote.stream_events(&a)
    );
}

/// AC2: repeating an empty download transfers zero documents and
/// moves no cursor.
#[tokio::test]
async fn empty_download_transfers_zero_documents() {
    let root = scratch("empty");
    let registry = registry().await;
    let remote = Arc::new(PagedRemote::new(2));
    let store = sync_store(&root);
    let sync = sync_service(registry, remote.clone(), store.clone());
    let alice = context_for("alice").await;
    let a = source_hrn_a();
    remote.set_stream(&a, vec![]);
    let report = sync
        .fetch_all(&alice, &a, REF, 2_000)
        .await
        .expect("empty download");
    assert!(report.already_up_to_date);
    assert_eq!(report.applied, 0);
    assert_eq!(report.tombstones_applied, 0);
    assert_eq!(report.cursor_after, 0);
    assert!(!report.needs_rebuild);
    assert!(store
        .staged_events(&key_for(&a))
        .await
        .expect("staged")
        .is_empty());
}

/// Expired cursor (retained window moved past the resume point):
/// typed apart from unreachable, marks `needs_rebuild` without
/// advancing the sequence, and the full paged rebuild recovers.
#[tokio::test]
async fn expired_cursor_marks_rebuild_without_advancing_then_rebuild_all_recovers() {
    let root = scratch("expired");
    let registry = registry().await;
    let remote = Arc::new(PagedRemote::new(2));
    let store = sync_store(&root);
    let sync = sync_service(registry, remote.clone(), store.clone());
    let alice = context_for("alice").await;
    let a = source_hrn_a();
    remote.set_stream(
        &a,
        vec![
            up(1, "HDB-1", "v1"),
            up(2, "HDB-2", "v1"),
            up(3, "HDB-3", "v1"),
            tomb(4, "HDB-1"),
            up(5, "HDB-4", "v1"),
            up(6, "HDB-5", "v1"),
        ],
    );
    remote.expire_at(&a, 2, 5);
    let expired = sync.fetch_all(&alice, &a, REF, 2_000).await;
    assert!(
        matches!(
            expired,
            Err(FederationError::CursorExpired {
                earliest_available: 5
            })
        ),
        "expiry must stay distinct from unreachable: {expired:?}"
    );
    let cursor = store
        .load_cursor(&key_for(&a))
        .await
        .expect("cursor")
        .expect("cursor");
    assert_eq!(cursor.sequence(), 2, "expiry must not advance the cursor");
    assert!(
        cursor.needs_rebuild(),
        "expiry must mark the cursor for rebuild"
    );
    assert_eq!(staged_seqs(&store, &a).await, vec![1, 2]);

    remote.clear_expired(&a, 2);
    let rebuilt = sync
        .rebuild_all(&alice, &a, REF, 2_100)
        .await
        .expect("paged rebuild");
    assert_eq!(rebuilt.applied, 6);
    assert_eq!(rebuilt.tombstones_applied, 1);
    assert_eq!(rebuilt.cursor_after, 6);
    assert_eq!(rebuilt.coverage, CoverageStatus::Complete);
    assert!(!rebuilt.needs_rebuild);
    assert_eq!(
        store.staged_events(&key_for(&a)).await.expect("staged"),
        remote.stream_events(&a)
    );
}

/// S1: a paged rebuild over a retained window that starts past
/// sequence 1 must not certify the truncated snapshot as
/// complete. The previous replica stays intact, the cursor is
/// marked for rebuild without moving, and the error is typed.
#[tokio::test]
async fn rebuild_all_rejects_truncated_window_and_keeps_prior_replica() {
    let root = scratch("truncated");
    let registry = registry().await;
    let remote = Arc::new(PagedRemote::new(2));
    let store = sync_store(&root);
    let sync = sync_service(registry, remote.clone(), store.clone());
    let alice = context_for("alice").await;
    let a = source_hrn_a();
    let prior = vec![up(1, "HDB-1", "v1"), up(2, "HDB-2", "v1")];
    remote.set_stream(&a, prior.clone());
    let seeded = sync
        .fetch_all(&alice, &a, REF, 2_000)
        .await
        .expect("seed prior replica");
    assert_eq!(seeded.cursor_after, 2);
    assert!(!seeded.needs_rebuild);

    // Retention purges sequences 1..=3; asking from zero now
    // serves only the retained window starting at 4.
    remote.set_stream(
        &a,
        vec![
            up(1, "HDB-1", "v1"),
            up(2, "HDB-2", "v1"),
            up(3, "HDB-3", "v1"),
            up(4, "HDB-4", "v1"),
            up(5, "HDB-5", "v1"),
            up(6, "HDB-6", "v1"),
        ],
    );
    remote.retain_from(&a, 4);
    let refused = sync.rebuild_all(&alice, &a, REF, 2_100).await;
    assert!(
        matches!(
            refused,
            Err(FederationError::IncompleteSnapshot {
                earliest_available: 4,
                expected_next: 1
            })
        ),
        "truncated snapshot must refuse typed: {refused:?}"
    );
    assert_eq!(
        store.staged_events(&key_for(&a)).await.expect("staged"),
        prior,
        "prior replica must survive the refused rebuild"
    );
    let cursor = store
        .load_cursor(&key_for(&a))
        .await
        .expect("cursor")
        .expect("cursor");
    assert_eq!(
        cursor.sequence(),
        2,
        "refused rebuild must not move the cursor"
    );
    assert!(
        cursor.needs_rebuild(),
        "refused rebuild must mark the cursor for rebuild"
    );
}

/// S1: a jump between snapshot pages (the first sequence of a
/// page is not the last sequence of the previous page plus one)
/// refuses the whole snapshot the same way, even though every
/// page individually is well formed and the window starts at 1.
#[tokio::test]
async fn rebuild_all_rejects_gap_between_pages_and_keeps_prior_replica() {
    let root = scratch("gap");
    let registry = registry().await;
    let remote = Arc::new(PagedRemote::new(2));
    let store = sync_store(&root);
    let sync = sync_service(registry, remote.clone(), store.clone());
    let alice = context_for("alice").await;
    let a = source_hrn_a();
    let prior = vec![up(1, "HDB-1", "v1"), up(2, "HDB-2", "v1")];
    remote.set_stream(&a, prior.clone());
    let seeded = sync
        .fetch_all(&alice, &a, REF, 2_000)
        .await
        .expect("seed prior replica");
    assert_eq!(seeded.cursor_after, 2);
    assert!(!seeded.needs_rebuild);

    remote.set_stream(
        &a,
        vec![
            up(1, "HDB-1", "v1"),
            up(2, "HDB-2", "v1"),
            up(3, "HDB-3", "v1"),
            up(4, "HDB-4", "v1"),
            up(5, "HDB-5", "v1"),
            up(6, "HDB-6", "v1"),
        ],
    );
    remote.drop_sequence(&a, 3);
    let refused = sync.rebuild_all(&alice, &a, REF, 2_100).await;
    assert!(
        matches!(
            refused,
            Err(FederationError::IncompleteSnapshot {
                earliest_available: 1,
                expected_next: 3
            })
        ),
        "gapped snapshot must refuse typed: {refused:?}"
    );
    assert_eq!(
        store.staged_events(&key_for(&a)).await.expect("staged"),
        prior,
        "prior replica must survive the refused rebuild"
    );
    let cursor = store
        .load_cursor(&key_for(&a))
        .await
        .expect("cursor")
        .expect("cursor");
    assert_eq!(
        cursor.sequence(),
        2,
        "refused rebuild must not move the cursor"
    );
    assert!(
        cursor.needs_rebuild(),
        "refused rebuild must mark the cursor for rebuild"
    );
}

/// S4: the single-page rebuild route propagates a remote
/// cursor expiry typed and marks the cursor, instead of
/// flattening it to a generic provider failure.
#[tokio::test]
async fn rebuild_propagates_cursor_expiry_typed_and_marks_cursor() {
    let root = scratch("rebuild-expired");
    let registry = registry().await;
    let remote = Arc::new(PagedRemote::new(2));
    let store = sync_store(&root);
    let sync = sync_service(registry, remote.clone(), store.clone());
    let alice = context_for("alice").await;
    let a = source_hrn_a();
    let prior = vec![up(1, "HDB-1", "v1"), up(2, "HDB-2", "v1")];
    remote.set_stream(&a, prior.clone());
    sync.fetch_all(&alice, &a, REF, 2_000)
        .await
        .expect("seed prior replica");

    remote.expire_at(&a, 0, 7);
    let refused = sync.rebuild(&alice, &a, REF, 2_100).await;
    assert!(
        matches!(
            refused,
            Err(FederationError::CursorExpired {
                earliest_available: 7
            })
        ),
        "single-page rebuild must propagate expiry typed: {refused:?}"
    );
    assert_eq!(
        store.staged_events(&key_for(&a)).await.expect("staged"),
        prior,
        "prior replica must survive the refused rebuild"
    );
    let cursor = store
        .load_cursor(&key_for(&a))
        .await
        .expect("cursor")
        .expect("cursor");
    assert_eq!(cursor.sequence(), 2, "expiry must not move the cursor");
    assert!(
        cursor.needs_rebuild(),
        "expiry on the rebuild route must mark the cursor"
    );
}

/// AC4: an interrupted multi-stream initial copy preserves the
/// completed streams and explains the pending one; healing and
/// repeating the batch converges without duplicating the streams
/// that already completed.
#[tokio::test]
async fn initial_copy_batch_preserves_completed_streams_and_explains_pending() {
    let root = scratch("batch");
    let registry = registry().await;
    let remote = Arc::new(PagedRemote::new(2));
    let store = sync_store(&root);
    let sync = sync_service(registry, remote.clone(), store.clone());
    let alice = context_for("alice").await;
    let (a, b) = (source_hrn_a(), source_hrn_b());
    remote.set_stream(
        &a,
        vec![
            up(1, "HDB-1", "a1"),
            up(2, "HDB-2", "a2"),
            up(3, "HDB-3", "a3"),
        ],
    );
    remote.set_stream(&b, vec![up(1, "HDB-1", "b1"), up(2, "HDB-2", "b2")]);
    remote.fail_at(&b, 0);
    let targets = vec![(a.clone(), REF.to_string()), (b.clone(), REF.to_string())];
    let first = sync.fetch_all_many(&alice, &targets, 2_000).await;
    assert_eq!(first.len(), 2);
    let done_a = first[0].result.as_ref().expect("stream a completes");
    assert_eq!(done_a.applied, 3);
    assert_eq!(done_a.cursor_after, 3);
    assert!(
        matches!(
            first[1].result,
            Err(FederationError::Provider(ProviderFailure::Unavailable))
        ),
        "stream b stays pending with its typed reason"
    );
    assert_eq!(
        staged_seqs(&store, &a).await,
        vec![1, 2, 3],
        "completed stream preserved"
    );
    assert!(store
        .load_cursor(&key_for(&b))
        .await
        .expect("cursor b")
        .is_none());

    remote.clear_fail(&b, 0);
    let second = sync.fetch_all_many(&alice, &targets, 2_100).await;
    let again_a = second[0].result.as_ref().expect("stream a rerun");
    assert!(again_a.already_up_to_date);
    assert_eq!(
        again_a.applied, 0,
        "completed stream is not duplicated on resume"
    );
    let done_b = second[1].result.as_ref().expect("stream b completes");
    assert_eq!(done_b.applied, 2);
    assert_eq!(
        store.staged_events(&key_for(&a)).await.expect("staged a"),
        remote.stream_events(&a)
    );
    assert_eq!(
        store.staged_events(&key_for(&b)).await.expect("staged b"),
        remote.stream_events(&b)
    );
}

async fn local_project(root: &Path, slug: &str, profile: SourceProfile) -> LocalProject {
    let params = LocalProjectParams {
        slug: slug.to_string(),
        source_key: source_hrn_a().canonical(),
        profile,
        ref_name: None,
        task_prefix: None,
        writer_id: "tester".to_string(),
    };
    LocalProject::create(root, params).expect("local project")
}

fn snapshot_dir(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn visit(dir: &Path, base: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let mut entries: Vec<PathBuf> = fs::read_dir(dir)
            .expect("read dir")
            .map(|e| e.expect("entry").path())
            .collect();
        entries.sort();
        for path in entries {
            if path.is_dir() {
                visit(&path, base, out);
            } else {
                out.insert(
                    path.strip_prefix(base).expect("relative").to_path_buf(),
                    fs::read(&path).expect("read file"),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    visit(root, root, &mut out);
    out
}

/// AC3 (engine half): a paged initial copy stages only inside the
/// Boards store. The project tree stays byte-identical and the
/// confirmed head does not move, so no Boards metadata lands in the
/// repository and staging never masquerades as integration.
#[tokio::test]
async fn initial_copy_writes_no_repository_files_and_moves_no_head() {
    let root = scratch("nowrites");
    let registry = registry().await;
    let remote = Arc::new(PagedRemote::new(2));
    let store = sync_store(&root);
    let sync = sync_service(registry, remote.clone(), store.clone());
    let alice = context_for("alice").await;
    let a = source_hrn_a();
    remote.set_stream(
        &a,
        vec![up(1, "HDB-9", "v1"), up(2, "HDB-8", "v1"), tomb(3, "HDB-9")],
    );

    let project_root = root.join("data").join("projects").join("demo");
    let project = local_project(&project_root, "demo", SourceProfile::ServiceManaged).await;
    project
        .create_task(NewTask {
            title: "Local task".to_string(),
            ..NewTask::default()
        })
        .await
        .expect("create local task");
    let head_before = project.confirmed_head().await.expect("head");
    let files_before = snapshot_dir(&project_root);

    let report = sync
        .fetch_all(&alice, &a, REF, 2_000)
        .await
        .expect("initial copy");
    assert_eq!(report.applied, 3);
    assert_eq!(
        snapshot_dir(&project_root),
        files_before,
        "download writes no repository files"
    );
    assert_eq!(project.confirmed_head().await.expect("head"), head_before);
    assert_eq!(staged_seqs(&store, &a).await, vec![1, 2, 3]);
}
