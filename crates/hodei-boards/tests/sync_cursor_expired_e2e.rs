//! End-to-end expired-cursor chain (HDB-389 S3): a real
//! `sync-page` 409 from the disposable sync HTTP server over
//! PostgreSQL surfaces through the real `HttpSyncAdapter` as a
//! typed `CursorExpired`, marks the persisted cursor for rebuild
//! and does not advance its sequence.
//!
//! The retained window is moved past the client's cursor by
//! deleting journal rows, the same simulation as the HDB-388
//! journal-page suite. Requires `HDB22_TEST_DATABASE_URL`
//! pointing at an empty database on a real PostgreSQL instance
//! (the same ephemeral `initdb` provisioning as
//! `native_sync_remote`, which uses the same variable) and the
//! `hosted-postgres` feature. Without the variable the test
//! fails loudly instead of passing vacuously. This binary is
//! separate from `native_sync_remote` so its `DROP TABLE`
//! provisioning never races that suite's shared database.

#![cfg(feature = "hosted-postgres")]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::federation::{FederationError, FetchSourceAdapter, HttpSyncAdapter, SyncService};
use hodei_boards::hosted::{EffectiveBundle, HostedAuthorizer, PolicyBundleDraft};
use hodei_boards::interfaces::remote_cli::{CredentialRef, RemoteClient, RemoteProfile};
use hodei_boards::interfaces::sync_http::{router as sync_router, SyncHttpState};
use hodei_boards::registry::{RegisterProject, RegisterSource, RegistryService};
use hodei_boards_core::{
    sha256_hex, AuthorityMode, CanonicalLocation, SourceCapabilities, SourceId, SyncCursorKey,
};
use hodei_boards_store::registry::InMemoryRegistryStore;
use hodei_boards_store::sqlite::SqliteOperationStore;
use hodei_boards_store::{
    HostedJournalEventInput, HostedJournalEventKind, PgOperationStore, SyncStore,
};
use hodei_hrn::Hrn;

static COUNTER: AtomicU64 = AtomicU64::new(0);
const REF: &str = "refs/heads/main";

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

const POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
"#;

fn authorizer() -> Arc<HostedAuthorizer> {
    let bundle: EffectiveBundle = PolicyBundleDraft::new("rev1", None, POLICY)
        .publish()
        .expect("bundle");
    Arc::new(HostedAuthorizer::new(bundle))
}

fn source_hrn() -> Hrn {
    Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-a",
    )
    .expect("source hrn")
}

fn project_hrn() -> Hrn {
    Hrn::new("hodei", "boards", "global", "acme", "Project", "proj").expect("project hrn")
}

fn sync_key() -> SyncCursorKey {
    SyncCursorKey::new("acme", source_hrn(), REF).expect("sync key")
}

fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "hodei-boards-hdb389e2e-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch");
    dir
}

async fn registry() -> Arc<RegistryService> {
    let store = Arc::new(InMemoryRegistryStore::new());
    let audit = Arc::new(InMemoryAuditSink::new());
    let service = Arc::new(RegistryService::new(store, audit));
    let alice = context_for("alice").await;
    service
        .register_source(
            &alice,
            RegisterSource {
                source_id: SourceId::new("src-a").expect("source id"),
                canonical_location: CanonicalLocation::new("git+file:///srv/src-a#backlog")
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
                project_path: "proj".to_string(),
                name: "Expired Cursor Project".to_string(),
                owner_source: SourceId::new("src-a").expect("owner id"),
                repositories: vec![],
            },
        )
        .expect("register project");
    service
}

fn test_database_url() -> String {
    std::env::var("HDB22_TEST_DATABASE_URL")
        .expect("HDB22_TEST_DATABASE_URL must point at a real empty PostgreSQL database")
}

async fn fresh_pool(url: &str) -> sqlx::PgPool {
    let pool = sqlx::PgPool::connect(url).await.expect("connect test pool");
    for table in [
        "hosted_journal_events",
        "hosted_journal_counters",
        "schema_migrations",
        "audit_outbox",
        "projection_entries",
        "projection_heads",
        "operational_receipts",
        "confirmed_heads",
        "operations",
        "writer_leases",
    ] {
        sqlx::query(&format!("DROP TABLE IF EXISTS {table}"))
            .execute(&pool)
            .await
            .expect("drop leftover table");
    }
    pool
}

fn upsert(item_id: &str, content: &str) -> HostedJournalEventInput {
    HostedJournalEventInput {
        item_id: item_id.to_string(),
        kind: HostedJournalEventKind::Upsert {
            content: content.to_string(),
        },
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expired_cursor_over_http_marks_rebuild_without_advancing() {
    let url = test_database_url();
    let pool = fresh_pool(&url).await;
    let delete_pool = pool.clone();
    let pg_store = Arc::new(PgOperationStore::from_pool(pool).await.expect("pg store"));
    let source_key = source_hrn().canonical();

    let seeded = pg_store
        .append_hosted_journal_events(
            &source_key,
            REF,
            &[upsert("HDB-1", "v1"), upsert("HDB-2", "v1")],
        )
        .await
        .expect("seed journal");
    assert_eq!(seeded, vec![1, 2]);

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind sync server");
    let port = listener.local_addr().expect("server addr").port();
    let app = sync_router(SyncHttpState::new(
        Arc::new(TestAuthenticator),
        authorizer(),
        pg_store.clone(),
        Some(project_hrn()),
        source_hrn(),
    ));
    let server_task = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve sync");
    });

    let profile = RemoteProfile {
        name: "expired-client".to_string(),
        server: format!("http://127.0.0.1:{port}"),
        account: "acme".to_string(),
        source: "src-a".to_string(),
        project_id: "proj".to_string(),
        ca_cert: None,
        token_digest: sha256_hex(b"alice"),
        credential: CredentialRef::Store,
    };
    let client = RemoteClient::with_token(profile, "alice".to_string()).expect("remote client");
    let adapter: Arc<dyn FetchSourceAdapter> = Arc::new(HttpSyncAdapter::new(client));
    let root = scratch("expired-e2e");
    let store = Arc::new(
        SqliteOperationStore::open_local(&root.join("sync").join("boards.db")).expect("sync store"),
    );
    let sync = SyncService::new(authorizer(), registry().await, adapter, store.clone());
    let alice = context_for("alice").await;

    let first = sync
        .fetch_all(&alice, &source_hrn(), REF, 2_000)
        .await
        .expect("initial fetch over http");
    assert_eq!(first.cursor_after, 2);
    assert!(!first.needs_rebuild);

    let appended = pg_store
        .append_hosted_journal_events(
            &source_key,
            REF,
            &[
                upsert("HDB-3", "v1"),
                upsert("HDB-4", "v1"),
                upsert("HDB-5", "v1"),
            ],
        )
        .await
        .expect("append after client cursor");
    assert_eq!(appended, vec![3, 4, 5]);

    // Retention purge: sequences 1..=3 are gone, so the client's
    // cursor at 2 now precedes the retained window (earliest 4).
    sqlx::query(
        "DELETE FROM hosted_journal_events \
         WHERE source_key = $1 AND ref_name = $2 AND sequence <= 3",
    )
    .bind(&source_key)
    .bind(REF)
    .execute(&delete_pool)
    .await
    .expect("simulate retention purge");

    let refused = sync.fetch(&alice, &source_hrn(), REF, 2_100).await;
    assert!(
        matches!(
            refused,
            Err(FederationError::CursorExpired {
                earliest_available: 4
            })
        ),
        "real http 409 must surface typed, never flattened: {refused:?}"
    );
    let cursor = store
        .load_cursor(&sync_key())
        .await
        .expect("cursor")
        .expect("cursor");
    assert_eq!(cursor.sequence(), 2, "expiry must not advance the cursor");
    assert!(
        cursor.needs_rebuild(),
        "expiry over http must mark the cursor for rebuild"
    );
    let staged_seqs: Vec<u64> = store
        .staged_events(&sync_key())
        .await
        .expect("staged")
        .iter()
        .map(hodei_boards_core::RemoteEvent::sequence)
        .collect();
    assert_eq!(staged_seqs, vec![1, 2], "staged replica stays untouched");
    server_task.abort();
}
