//! Native Boards sync journey (HDB-364): two real clients over
//! loopback HTTP against a disposable Boards server backed by
//! PostgreSQL. A publishes creates/edits and receives verifiable
//! receipts; B stages pages without touching its working tree,
//! integrates them through the existing field merge, and a
//! second download reapplies nothing. A push after the remote
//! advanced converges; a field conflict stays retained with its
//! candidate and is never pushed. Unreachable, corrupt and
//! gapped answers are typed failures that move no cursor, and a
//! retry after a lost response recovers the original receipt
//! without duplicating events. No Git participates anywhere.
//!
//! Requires `HDB22_TEST_DATABASE_URL` pointing at an empty
//! database on a real PostgreSQL instance (the same ephemeral
//! `initdb` provisioning as the other hosted suites) and the
//! `hosted-postgres` feature. Without the variable the test
//! fails loudly instead of passing vacuously. One sequential
//! test drives every phase against the shared database, like
//! the sibling hosted suites.

#![cfg(feature = "hosted-postgres")]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::federation::{
    FetchSourceAdapter, HttpSyncAdapter, PublishBatch, PublishEvent, PublishSourceAdapter,
    SyncService,
};
use hodei_boards::hosted::{EffectiveBundle, HostedAuthorizer, PolicyBundleDraft};
use hodei_boards::interfaces::remote_cli::{CredentialRef, RemoteClient, RemoteProfile};
use hodei_boards::interfaces::sync_http::{router as sync_router, SyncHttpState};
use hodei_boards::registry::{RegisterProject, RegisterSource, RegistryService};
use hodei_boards::sync_presentation::present_sync_report;
use hodei_boards::task_changes::{
    local_binding, preview_changes, publish_merged_change, pull_changes, ChangeEdit,
    PreloadedClaims, PreviewItemRequest,
};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    sha256_hex, AuthorityMode, BacklogSource, CanonicalLocation, ItemReceipt, ProviderFailure,
    SourceCapabilities, SourceId, SyncCursorKey,
};
use hodei_boards_store::registry::InMemoryRegistryStore;
use hodei_boards_store::sqlite::SqliteOperationStore;
use hodei_boards_store::{PgOperationStore, SyncStore};
use hodei_hrn::Hrn;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

static COUNTER: AtomicU64 = AtomicU64::new(0);
const NOW: i64 = 1_800_000_100;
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
        "hodei-boards-hdb364-{tag}-{}-{nanos}-{counter}",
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
                name: "Native Sync Project".to_string(),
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

fn profile(name: &str, port: u16) -> RemoteProfile {
    RemoteProfile {
        name: name.to_string(),
        server: format!("http://127.0.0.1:{port}"),
        account: "acme".to_string(),
        source: "src-a".to_string(),
        project_id: "proj".to_string(),
        ca_cert: None,
        token_digest: sha256_hex(b"alice"),
        credential: CredentialRef::Store,
    }
}

fn http_adapter(name: &str, port: u16) -> Arc<HttpSyncAdapter> {
    let client =
        RemoteClient::with_token(profile(name, port), "alice".to_string()).expect("remote client");
    Arc::new(HttpSyncAdapter::new(client))
}

#[derive(Clone)]
struct CountingAdapter {
    inner: Arc<HttpSyncAdapter>,
    fetch_calls: Arc<AtomicUsize>,
}

#[async_trait]
impl FetchSourceAdapter for CountingAdapter {
    async fn fetch_events(
        &self,
        source: &BacklogSource,
        ref_name: &str,
        after_sequence: u64,
    ) -> Result<hodei_boards_core::FetchPage, ProviderFailure> {
        self.fetch_calls.fetch_add(1, Ordering::SeqCst);
        self.inner
            .fetch_events(source, ref_name, after_sequence)
            .await
    }
}

fn sync_service(
    registry: Arc<RegistryService>,
    adapter: Arc<dyn FetchSourceAdapter>,
    root: &Path,
) -> (Arc<SyncService>, Arc<SqliteOperationStore>) {
    let store = Arc::new(
        SqliteOperationStore::open_local(&root.join("sync").join("boards.db")).expect("sync store"),
    );
    let service = Arc::new(SyncService::new(
        authorizer(),
        registry,
        adapter,
        store.clone(),
    ));
    (service, store)
}

fn unique_project(tag: &str) -> PathBuf {
    let root = scratch(tag);
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Native Sync Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, title: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n\n## Acceptance Criteria\n\n- [ ] criterion one\n- [ ] criterion two\n\n## Comments\n\n<!-- COMMENTS:BEGIN -->\nauthor: alice\ncreated: 2026-01-02 10:00\n---\nbase note\n---\n<!-- COMMENTS:END -->\n"
    );
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    fs::write(&path, content).expect("write task");
    path
}

fn project(root: &Path) -> ProjectContext {
    ProjectContext::open(root).expect("project")
}

fn binding(root: &Path) -> hodei_boards_core::ProposalBinding {
    local_binding(&project(root), "alice")
}

fn load_task(root: &Path, id: &str) -> (Task, String) {
    let found = task::load_tasks(&project(root))
        .expect("load tasks")
        .into_iter()
        .find(|candidate| candidate.id == id)
        .expect("task present");
    let path = found.file_path.clone().expect("task path");
    let content = fs::read_to_string(&path).expect("read task");
    (found, content)
}

fn replace_in_file(path: &Path, from: &str, to: &str) {
    let content = fs::read_to_string(path).expect("read task file");
    let updated = content.replace(from, to);
    assert_ne!(updated, content, "replacement must apply in {path:?}");
    fs::write(path, updated).expect("write task file");
}

fn preview(root: &Path, items: Vec<(String, ChangeEdit)>) -> (String, Value) {
    let requests: Vec<PreviewItemRequest> = items
        .into_iter()
        .map(|(task_id, edit)| PreviewItemRequest { task_id, edit })
        .collect();
    let value = preview_changes(
        &project(root),
        &binding(root),
        &requests,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("preview");
    let token = value["token"].as_str().expect("token").to_string();
    (token, value)
}

fn item<'a>(value: &'a Value, task_id: &str) -> &'a Value {
    value["items"]
        .as_array()
        .expect("items array")
        .iter()
        .find(|entry| entry["taskId"] == task_id)
        .unwrap_or_else(|| panic!("no item for {task_id}: {value}"))
}

/// One-shot raw HTTP responder for corrupt/gapped page cases: the
/// real client parses real HTTP framing, the payload is the lie.
async fn spawn_raw_server(body: String) -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind raw server");
    let port = listener.local_addr().expect("raw addr").port();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 16_384];
            let _ = stream.read(&mut buf).await;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    port
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_http_sync_two_clients_converge_idempotently() {
    let url = test_database_url();
    let pool = fresh_pool(&url).await;
    let pg_store = Arc::new(PgOperationStore::from_pool(pool).await.expect("pg store"));
    let registry = registry().await;
    let alice = context_for("alice").await;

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

    let root = scratch("journey");
    let project_a = unique_project("a");
    let project_b = unique_project("b");
    let a_task1 = write_task(&project_a, "TASK-1", "Alpha");
    let a_task2 = write_task(&project_a, "TASK-2", "Gamma");
    let b_task1 = write_task(&project_b, "TASK-1", "Alpha");
    let b_task2 = write_task(&project_b, "TASK-2", "Gamma");

    let adapter_a = http_adapter("a", port);
    let adapter_b = http_adapter("b", port);
    let fetch_a: Arc<dyn FetchSourceAdapter> = adapter_a.clone();
    let fetch_b: Arc<dyn FetchSourceAdapter> = adapter_b.clone();
    let publish_a: Arc<dyn PublishSourceAdapter> = adapter_a.clone();
    let publish_b: Arc<dyn PublishSourceAdapter> = adapter_b.clone();
    let source = registry
        .select_source_hrn(&alice, &source_hrn())
        .expect("select source");

    let (_sync_a, _store_a) = sync_service(registry.clone(), fetch_a, &root.join("a"));
    let (sync_b, store_b) = sync_service(registry.clone(), fetch_b, &root.join("b"));

    // AC5 first: A publishes batch 1; a retry after a lost
    // response recovers the same receipt identity and publishes
    // nothing twice; the same key with a different body fails.
    replace_in_file(&a_task1, "title: Alpha", "title: Beta");
    replace_in_file(&a_task2, "status: To Do", "status: In Progress");
    let batch1 = PublishBatch {
        idempotency_key: "a-batch-1".to_string(),
        writer_id: "client-a".to_string(),
        events: vec![
            PublishEvent {
                item_id: "TASK-1".to_string(),
                content: Some(fs::read_to_string(&a_task1).expect("a task1")),
            },
            PublishEvent {
                item_id: "TASK-2".to_string(),
                content: Some(fs::read_to_string(&a_task2).expect("a task2")),
            },
        ],
    };
    let receipt1 = publish_a
        .publish_events(&source, REF, &batch1)
        .await
        .expect("publish batch1");
    assert_eq!(receipt1.sequences, vec![1, 2]);
    assert_eq!(receipt1.idempotency_key, "a-batch-1");
    assert_eq!(receipt1.confirmed_ref_value, REF);
    let receipt1_retry = publish_a
        .publish_events(&source, REF, &batch1)
        .await
        .expect("retry batch1 after lost response");
    assert_eq!(receipt1_retry.idempotency_key, receipt1.idempotency_key);
    assert_eq!(receipt1_retry.writer_id, receipt1.writer_id);
    assert_eq!(receipt1_retry.generation, receipt1.generation);
    assert_eq!(receipt1_retry.confirmed_commit, receipt1.confirmed_commit);
    assert_eq!(
        receipt1_retry.confirmed_ref_value,
        receipt1.confirmed_ref_value
    );
    let journal = pg_store
        .hosted_journal_page_after(&source_hrn().canonical(), REF, 0, 100)
        .await
        .expect("journal page");
    assert_eq!(journal.events.len(), 2, "retry must not duplicate events");
    let mut different = batch1.clone();
    different.events[0].content = Some("---\nid: TASK-1\ntitle: Other\n---\n".to_string());
    assert_eq!(
        publish_a.publish_events(&source, REF, &different).await,
        Err(ProviderFailure::Unavailable),
        "same key with a different body must be refused"
    );
    let journal = pg_store
        .hosted_journal_page_after(&source_hrn().canonical(), REF, 0, 100)
        .await
        .expect("journal page after conflict");
    assert_eq!(journal.events.len(), 2);

    // AC1: B stages both pages without modifying its tree, then
    // integrates through the existing merge; a second download
    // reapplies nothing and does not move the cursor.
    let b_task1_before = fs::read(&b_task1).expect("b task1 before");
    let b_task2_before = fs::read(&b_task2).expect("b task2 before");
    let report = sync_b
        .fetch(&alice, &source_hrn(), REF, NOW)
        .await
        .expect("b first fetch");
    assert_eq!(report.applied, 2);
    assert_eq!(report.cursor_before, 0);
    assert_eq!(report.cursor_after, 2);
    assert_eq!(
        fs::read(&b_task1).expect("b task1 after fetch"),
        b_task1_before
    );
    assert_eq!(
        fs::read(&b_task2).expect("b task2 after fetch"),
        b_task2_before
    );
    let staged = store_b.staged_events(&sync_key()).await.expect("b staged");
    assert_eq!(staged.len(), 2);

    let (token_b, _) = preview(
        &project_b,
        vec![
            (
                "TASK-1".to_string(),
                ChangeEdit {
                    comments_append: vec!["b note".to_string()],
                    comment_author: Some("alice".to_string()),
                    ..ChangeEdit::default()
                },
            ),
            ("TASK-2".to_string(), ChangeEdit::default()),
        ],
    );
    let pulled = pull_changes(
        &project(&project_b),
        &token_b,
        &binding(&project_b),
        &staged,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("b pull");
    assert_eq!(
        item(&pulled, "TASK-1")["outcome"],
        json!("converged"),
        "{pulled}"
    );
    assert_eq!(
        item(&pulled, "TASK-2")["outcome"],
        json!("converged"),
        "{pulled}"
    );
    let merged_token = pulled["previewToken"]
        .as_str()
        .expect("merged token")
        .to_string();
    let published = publish_merged_change(
        &project(&project_b),
        &merged_token,
        &binding(&project_b),
        Some("b-ac1"),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("b publish merged");
    assert_eq!(published["receipt"]["confirmed"], json!(2), "{published}");
    let (b1_task, _) = load_task(&project_b, "TASK-1");
    assert_eq!(b1_task.title, "Beta");
    assert!(b1_task.comments.iter().any(|c| c.body == "b note"));
    let (b2_task, _) = load_task(&project_b, "TASK-2");
    assert_eq!(b2_task.status, "In Progress");

    let second = sync_b
        .fetch(&alice, &source_hrn(), REF, NOW + 10)
        .await
        .expect("b second fetch");
    assert!(second.already_up_to_date);
    assert_eq!(second.applied, 0);
    assert_eq!(second.cursor_before, 2);
    assert_eq!(second.cursor_after, 2);
    assert_eq!(
        store_b
            .staged_events(&sync_key())
            .await
            .expect("staged")
            .len(),
        2
    );

    // AC2: A advances the remote again. B's title edit diverges
    // from A's title edit (conflict retained with candidate),
    // while TASK-2 converges. B pushes only the converged item.
    replace_in_file(&a_task1, "title: Beta", "title: Alpha A2");
    replace_in_file(&a_task2, "title: Gamma", "title: Gamma A2");
    let batch2 = PublishBatch {
        idempotency_key: "a-batch-2".to_string(),
        writer_id: "client-a".to_string(),
        events: vec![
            PublishEvent {
                item_id: "TASK-1".to_string(),
                content: Some(fs::read_to_string(&a_task1).expect("a task1 v2")),
            },
            PublishEvent {
                item_id: "TASK-2".to_string(),
                content: Some(fs::read_to_string(&a_task2).expect("a task2 v2")),
            },
        ],
    };
    let receipt2 = publish_a
        .publish_events(&source, REF, &batch2)
        .await
        .expect("publish batch2");
    assert_eq!(receipt2.sequences, vec![3, 4]);

    let (token_b2, _) = preview(
        &project_b,
        vec![
            (
                "TASK-1".to_string(),
                ChangeEdit {
                    title: Some("Beta B-local".to_string()),
                    ..ChangeEdit::default()
                },
            ),
            (
                "TASK-2".to_string(),
                ChangeEdit {
                    comments_append: vec!["b2 note".to_string()],
                    comment_author: Some("alice".to_string()),
                    ..ChangeEdit::default()
                },
            ),
        ],
    );
    let fetch2 = sync_b
        .fetch(&alice, &source_hrn(), REF, NOW + 20)
        .await
        .expect("b fetch after a advanced");
    assert_eq!(fetch2.applied, 2);
    assert_eq!(fetch2.cursor_after, 4);
    let staged2 = store_b.staged_events(&sync_key()).await.expect("b staged2");
    assert_eq!(staged2.len(), 4);
    let pulled2 = pull_changes(
        &project(&project_b),
        &token_b2,
        &binding(&project_b),
        &staged2,
        &PreloadedClaims::new(),
        NOW + 20,
        None,
    )
    .expect("b pull2");
    let conflicted = item(&pulled2, "TASK-1");
    assert_eq!(conflicted["outcome"], json!("conflicted"), "{pulled2}");
    assert_eq!(conflicted["preservedCandidate"], json!(true), "{pulled2}");
    assert!(
        conflicted["conflicts"]
            .as_array()
            .expect("conflicts")
            .iter()
            .any(|entry| entry["field"] == json!("title")),
        "title conflict retained per field: {conflicted}"
    );
    assert_eq!(
        item(&pulled2, "TASK-2")["outcome"],
        json!("converged"),
        "{pulled2}"
    );
    let (b1_before2, b1_content_before2) = load_task(&project_b, "TASK-1");
    assert_eq!(b1_before2.title, "Beta");
    let merged_token2 = pulled2["previewToken"]
        .as_str()
        .expect("merged token2")
        .to_string();
    let published2 = publish_merged_change(
        &project(&project_b),
        &merged_token2,
        &binding(&project_b),
        Some("b-ac2"),
        &PreloadedClaims::new(),
        NOW + 20,
        None,
    )
    .expect("b publish merged2");
    // The conflicted item is not written; the converged one is.
    let (b1_after2, b1_content_after2) = load_task(&project_b, "TASK-1");
    assert_eq!(b1_after2.title, "Beta");
    assert_eq!(b1_content_after2, b1_content_before2);
    assert!(!b1_content_after2.contains("Beta B-local"));
    let (b2_task2, b2_content) = load_task(&project_b, "TASK-2");
    assert_eq!(b2_task2.title, "Gamma A2");
    assert!(b2_task2.comments.iter().any(|c| c.body == "b2 note"));
    let _ = published2;

    let batch_b = PublishBatch {
        idempotency_key: "b-batch-2".to_string(),
        writer_id: "client-b".to_string(),
        events: vec![PublishEvent {
            item_id: "TASK-2".to_string(),
            content: Some(b2_content),
        }],
    };
    let receipt_b = publish_b
        .publish_events(&source, REF, &batch_b)
        .await
        .expect("b push converged task2");
    assert_eq!(receipt_b.sequences, vec![5]);
    let tail = pg_store
        .hosted_journal_page_after(&source_hrn().canonical(), REF, 4, 100)
        .await
        .expect("journal tail");
    assert_eq!(tail.events.len(), 1);
    assert_eq!(tail.events[0].item_id(), "TASK-2");
    assert!(
        !tail.events[0]
            .kind()
            .content()
            .unwrap_or_default()
            .contains("Beta B-local"),
        "conflicted candidate must never be pushed"
    );
    // Push does not move the fetch cursor; only staging does.
    let cursor_b = store_b
        .load_cursor(&sync_key())
        .await
        .expect("b cursor")
        .expect("b cursor present");
    assert_eq!(cursor_b.sequence(), 4);

    // AC3 (receipt): the remote receipt, and only it, presents
    // confirmed_by_receipt; without it the item stays pending.
    let remote_receipt = json!({
        "items": [ItemReceipt::confirmed(
            "b-batch-2",
            "TASK-2",
            None,
            &receipt_b.confirmed_commit,
            false
        )]
    });
    let report_with_receipt = json!({
        "items": [{"taskId": "TASK-2", "disposition": "publish"}],
        "remoteReceipt": remote_receipt,
    });
    let presentation = present_sync_report(&report_with_receipt);
    assert_eq!(presentation.confirmed_by_receipt, 1);
    assert_eq!(presentation.items[0].state.as_str(), "confirmed_by_receipt");
    let report_without = json!({
        "items": [{"taskId": "TASK-2", "disposition": "publish"}],
        "remoteReceipt": Value::Null,
    });
    let presentation = present_sync_report(&report_without);
    assert_eq!(presentation.confirmed_by_receipt, 0);
    assert_eq!(presentation.items[0].state.as_str(), "pending_remote");

    // AC3 (errors): unreachable and corrupt answers are typed
    // provider failures and move neither cursor nor staging.
    let counting_calls = Arc::new(AtomicUsize::new(0));
    let unreachable_adapter = CountingAdapter {
        inner: http_adapter("unreachable", 1),
        fetch_calls: counting_calls.clone(),
    };
    let unreachable_fetch: Arc<dyn FetchSourceAdapter> = Arc::new(unreachable_adapter);
    let (sync_c, store_c) = sync_service(registry.clone(), unreachable_fetch, &root.join("c"));
    let unreachable = sync_c
        .fetch(&alice, &source_hrn(), REF, NOW + 30)
        .await
        .expect_err("unreachable fetch must fail typed");
    assert_eq!(
        unreachable,
        hodei_boards::federation::FederationError::Provider(ProviderFailure::Unavailable)
    );
    assert_eq!(counting_calls.load(Ordering::SeqCst), 1);
    assert!(store_c
        .load_cursor(&sync_key())
        .await
        .expect("c cursor")
        .is_none());
    assert!(store_c
        .staged_events(&sync_key())
        .await
        .expect("c staged")
        .is_empty());

    // AC4: status is computed from persisted facts only — with
    // the same unreachable adapter it opens no network at all.
    let calls_before = counting_calls.load(Ordering::SeqCst);
    let status = sync_c
        .status(
            &alice,
            &source_hrn(),
            REF,
            Some("boards:0".to_string()),
            0,
            NOW + 30,
            3_600,
        )
        .await
        .expect("offline status");
    assert_eq!(status.cursor_sequence(), 0);
    assert_eq!(counting_calls.load(Ordering::SeqCst), calls_before);

    // Corrupt answer against a client that already staged the
    // full journal: cursor and staging survive untouched.
    let corrupt_port = spawn_raw_server("xxxxx".to_string()).await;
    let corrupt_fetch: Arc<dyn FetchSourceAdapter> = http_adapter("corrupt", corrupt_port);
    let corrupt_service = SyncService::new(
        authorizer(),
        registry.clone(),
        corrupt_fetch,
        store_b.clone(),
    );
    let corrupt = corrupt_service
        .fetch(&alice, &source_hrn(), REF, NOW + 40)
        .await
        .expect_err("corrupt page must fail typed");
    assert_eq!(
        corrupt,
        hodei_boards::federation::FederationError::Provider(ProviderFailure::Unavailable)
    );
    let cursor_b = store_b
        .load_cursor(&sync_key())
        .await
        .expect("b cursor after corrupt")
        .expect("b cursor present");
    assert_eq!(cursor_b.sequence(), 4);
    assert_eq!(
        store_b
            .staged_events(&sync_key())
            .await
            .expect("staged")
            .len(),
        4
    );

    // Unexpected sequence: a page starting past the cursor is a
    // gap — rebuild is flagged and the cursor does not advance.
    let gap_body = json!({
        "refName": REF,
        "afterSequence": 4,
        "earliestAvailable": 90,
        "complete": true,
        "observedAtUnix": NOW + 50,
        "revision": {"kind": "provider-generation", "provider": "hodei-boards", "value": "seq-99"},
        "events": [{"sequence": 99, "itemId": "TASK-9", "kind": "upsert", "content": "gap body"}],
    })
    .to_string();
    let gap_port = spawn_raw_server(gap_body).await;
    let gap_fetch: Arc<dyn FetchSourceAdapter> = http_adapter("gap", gap_port);
    let gap_service = SyncService::new(authorizer(), registry.clone(), gap_fetch, store_b.clone());
    let gapped = gap_service
        .fetch(&alice, &source_hrn(), REF, NOW + 50)
        .await
        .expect("gap is a report, not an error");
    assert!(gapped.needs_rebuild);
    assert_eq!(gapped.cursor_before, 4);
    assert_eq!(gapped.cursor_after, 4);
    let cursor_b = store_b
        .load_cursor(&sync_key())
        .await
        .expect("b cursor after gap")
        .expect("b cursor present");
    assert_eq!(cursor_b.sequence(), 4);
    assert_eq!(
        store_b
            .staged_events(&sync_key())
            .await
            .expect("staged")
            .len(),
        4
    );

    server_task.abort();
    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&project_a);
    let _ = fs::remove_dir_all(&project_b);
}
