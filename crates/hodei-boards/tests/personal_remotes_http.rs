//! Personal remotes over real HTTP (HDB-365): two local clients
//! without Git against a disposable Boards sync server backed by
//! PostgreSQL, driven through the production personal composition
//! (`build_composition` + fetch/pull/push/status functions).
//!
//! Client A publishes its initial board item with a receipt;
//! client B fetches without touching its tree, pulls (initial
//! materialization), edits and pushes idempotently; A then
//! observes B's event as behind; a both-sided divergence on B is
//! retained as a conflict and never pushed. A second space with a
//! homonymous item keeps its own cursor and coverage.
//!
//! Requires `HDB22_TEST_DATABASE_URL` pointing at an empty
//! database on a real PostgreSQL instance (the same ephemeral
//! `initdb` provisioning as the other hosted suites) and the
//! `hosted-postgres` feature. Without the variable the test
//! fails loudly instead of passing vacuously.

#![cfg(feature = "hosted-postgres")]

use std::path::PathBuf;
use std::sync::Arc;

use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::federation::{PublishBatch, PublishEvent, PublishSourceAdapter};
use hodei_boards::hosted::{EffectiveBundle, HostedAuthorizer, PolicyBundleDraft};
use hodei_boards::interfaces::personal_remotes::{
    build_composition, integrate_pull, pending_push, push_pending, scan_local_tasks, status_json,
    PersonalComposition, PersonalRemote, PersonalSyncState, DEFAULT_REF,
};
use hodei_boards::interfaces::sync_http::{router as sync_router, SyncHttpState};
use hodei_boards_backlog::project::{initialize_project, InitOptions, ProjectContext};
use hodei_boards_core::{SyncMode, SyncPolicy};
use hodei_boards_store::{PgOperationStore, SyncStore};
use hodei_hrn::Hrn;
use serde_json::json;

const NOW: i64 = 1_800_000_100;

const POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-a");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-b");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-b");
"#;

struct TestAuthenticator;

#[async_trait::async_trait]
impl PrincipalAuthenticator for TestAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        match credentials {
            Credentials::Bearer(token) if token == "alice" => Ok(PrincipalClaims::new(
                PrincipalId::new("hrn:hodei:iam:global:acme:User/alice")
                    .map_err(|_| AuthenticationError::InvalidCredentials)?,
                AccountId::new("acme").map_err(|_| AuthenticationError::InvalidCredentials)?,
            )),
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

fn authorizer() -> Arc<HostedAuthorizer> {
    let bundle: EffectiveBundle = PolicyBundleDraft::new("rev1", None, POLICY)
        .publish()
        .expect("bundle");
    Arc::new(HostedAuthorizer::new(bundle))
}

fn source_hrn(source: &str) -> Hrn {
    Hrn::new("hodei", "boards", "global", "acme", "BacklogSource", source).expect("source hrn")
}

fn project_hrn() -> Hrn {
    Hrn::new("hodei", "boards", "global", "acme", "Project", "proj").expect("project hrn")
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

fn scratch(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb365-http-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("scratch");
    root
}

fn local_project(root: &PathBuf, tag: &str) -> PathBuf {
    let dir = root.join(tag);
    initialize_project(
        &dir,
        &InitOptions {
            project_name: format!("Client {tag}"),
            no_git: true,
            ..InitOptions::default()
        },
    )
    .expect("init local project");
    dir
}

fn task_md(title: &str) -> String {
    format!(
        "---\nid: TASK-1\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n\n- [ ] criterion one\n\n## Comments\n\n<!-- COMMENTS:BEGIN -->\nauthor: alice\ncreated: 2026-01-02 10:00\n---\nbase note\n---\n<!-- COMMENTS:END -->\n"
    )
}

fn remote(name: &str, port: u16, source: &str, local_path: &PathBuf) -> PersonalRemote {
    PersonalRemote {
        name: name.to_string(),
        server: format!("http://127.0.0.1:{port}"),
        ca_cert: None,
        token_env: Some("HDB365_E2E_TOKEN".to_string()),
        actor: Some("alice".to_string()),
        account: Some("acme".to_string()),
        project: Some("proj".to_string()),
        source: Some(source.to_string()),
        ref_name: DEFAULT_REF.to_string(),
        local_path: Some(local_path.display().to_string()),
    }
}

async fn composition(
    remote: &PersonalRemote,
    scratch_dir: &PathBuf,
    tag: &str,
) -> PersonalComposition {
    build_composition(
        remote,
        "alice",
        "alice",
        "HDB365_E2E_TOKEN",
        &scratch_dir.join(format!("{tag}-sync.sqlite")),
    )
    .await
    .expect("personal composition")
}

async fn spawn_server(
    store: Arc<PgOperationStore>,
    source: &str,
) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind sync server");
    let port = listener.local_addr().expect("server addr").port();
    let app = sync_router(SyncHttpState::new(
        Arc::new(TestAuthenticator),
        authorizer(),
        store,
        Some(project_hrn()),
        source_hrn(source),
    ));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve sync");
    });
    (port, task)
}

fn write_local_task(project_dir: &PathBuf, content: &str) -> PathBuf {
    let project = ProjectContext::open(project_dir).expect("open project");
    let path = project.backlog_path.join("tasks").join("task-1.md");
    std::fs::write(&path, content).expect("write task");
    path
}

#[tokio::test(flavor = "multi_thread")]
async fn two_clients_clone_fetch_pull_push_and_retain_conflicts_over_http() {
    let _alice = context_for("alice").await;
    let pool = fresh_pool(&test_database_url()).await;
    let pg_store = Arc::new(PgOperationStore::from_pool(pool).await.expect("pg store"));
    let (port_a, _server_a) = spawn_server(pg_store.clone(), "src-a").await;
    let (port_b, _server_b) = spawn_server(pg_store.clone(), "src-b").await;

    let root = scratch("journey");
    let dir_a = local_project(&root, "a");
    let dir_b = local_project(&root, "b");
    let dir_b2 = local_project(&root, "b2");
    let remote_a = remote("origin", port_a, "src-a", &dir_a);
    let remote_b = remote("origin", port_a, "src-a", &dir_b);
    let remote_b2 = remote("origin-b", port_b, "src-b", &dir_b2);

    let comp_a = composition(&remote_a, &root, "a").await;
    let comp_b = composition(&remote_b, &root, "b").await;
    let comp_b2 = composition(&remote_b2, &root, "b2").await;
    let project_a = ProjectContext::open(&dir_a).expect("project a");
    let project_b = ProjectContext::open(&dir_b).expect("project b");
    let project_b2 = ProjectContext::open(&dir_b2).expect("project b2");

    // A publishes its initial item; only the receipt confirms it.
    let mut state_a = PersonalSyncState::default();
    write_local_task(&dir_a, &task_md("Alpha"));
    let pushed_a = push_pending(&comp_a, &remote_a, "alice", &project_a, &mut state_a, false)
        .await
        .expect("a initial push");
    assert_eq!(pushed_a.pending, vec!["TASK-1".to_string()]);
    let receipt_a = pushed_a.receipt.expect("a receipt");
    assert_eq!(receipt_a["state"], json!("confirmed"));
    assert_eq!(receipt_a["sequences"], json!([1]));
    // Repeating the same push converges without a second receipt.
    let pushed_a2 = push_pending(&comp_a, &remote_a, "alice", &project_a, &mut state_a, false)
        .await
        .expect("a repeat push");
    assert!(pushed_a2.pending.is_empty() && pushed_a2.receipt.is_none());

    // B fetches: pages stage and the cursor advances, tree untouched.
    let policy = SyncPolicy::new(SyncMode::Manual);
    let advance = comp_b
        .sync
        .sync_fetch(
            &comp_b.context,
            &comp_b.source_hrn,
            DEFAULT_REF,
            NOW,
            &policy,
        )
        .await
        .expect("b fetch");
    let report = advance.report.expect("b fetch report");
    assert_eq!(report.applied, 1);
    assert_eq!(report.cursor_before, 0);
    assert_eq!(report.cursor_after, 1);
    assert!(
        scan_local_tasks(&project_b).expect("b tree").is_empty(),
        "fetch must not modify the working tree"
    );

    // B pulls: the staged-only item materializes (initial copy).
    let mut state_b = PersonalSyncState::default();
    let key_b =
        hodei_boards_core::SyncCursorKey::new("acme", comp_b.source_hrn.clone(), DEFAULT_REF)
            .expect("b key");
    let staged_b = comp_b.store.staged_events(&key_b).await.expect("b staged");
    let pulled_b = integrate_pull(
        &project_b,
        "alice",
        "personal-pull-b-1",
        &staged_b,
        &mut state_b,
        NOW,
    )
    .expect("b pull");
    assert_eq!(pulled_b.materialized, vec!["TASK-1".to_string()]);
    let b_local = scan_local_tasks(&project_b).expect("b after pull");
    assert_eq!(b_local["TASK-1"].content, task_md("Alpha"));

    // B edits and pushes; the repeat converges with no duplication.
    std::fs::write(&b_local["TASK-1"].path, task_md("Beta")).expect("b edit");
    let pushed_b = push_pending(&comp_b, &remote_b, "alice", &project_b, &mut state_b, false)
        .await
        .expect("b push");
    assert_eq!(pushed_b.pending, vec!["TASK-1".to_string()]);
    assert_eq!(
        pushed_b.receipt.expect("b receipt")["sequences"],
        json!([2])
    );
    let pushed_b2 = push_pending(&comp_b, &remote_b, "alice", &project_b, &mut state_b, false)
        .await
        .expect("b repeat push");
    assert!(pushed_b2.pending.is_empty() && pushed_b2.receipt.is_none());
    let journal = pg_store
        .hosted_journal_page_after(&source_hrn("src-a").canonical(), DEFAULT_REF, 0, 100)
        .await
        .expect("journal");
    assert_eq!(
        journal.events.len(),
        2,
        "idempotent push must not duplicate"
    );

    // A fetches B's event: staged behind, not integrated.
    let advance_a = comp_a
        .sync
        .sync_fetch(
            &comp_a.context,
            &comp_a.source_hrn,
            DEFAULT_REF,
            NOW + 10,
            &policy,
        )
        .await
        .expect("a fetch");
    assert_eq!(advance_a.report.expect("a report").cursor_after, 2);
    let status_a = status_json(
        &*comp_a.store,
        &remote_a,
        Some(&project_a),
        &state_a,
        NOW + 10,
    )
    .await
    .expect("a status");
    assert_eq!(status_a["behind"], json!(["TASK-1"]));
    assert_eq!(status_a["ahead"], json!([]));
    let a_local = scan_local_tasks(&project_a).expect("a tree");
    assert_eq!(
        a_local["TASK-1"].content,
        task_md("Alpha"),
        "status/fetch changed no file"
    );

    // Both-sided divergence: B edits unpushed, A publishes v3;
    // B's pull retains the local candidate and never pushes it.
    std::fs::write(&b_local["TASK-1"].path, task_md("Beta B-local")).expect("b local edit");
    let batch_a3 = PublishBatch {
        idempotency_key: "a-batch-3".to_string(),
        writer_id: "alice".to_string(),
        events: vec![PublishEvent {
            item_id: "TASK-1".to_string(),
            content: Some(task_md("Alpha A2")),
        }],
    };
    let receipt_a3 = comp_a
        .publisher
        .publish_events(&comp_a.source, DEFAULT_REF, &batch_a3)
        .await
        .expect("a publish v3");
    assert_eq!(receipt_a3.sequences, vec![3]);
    comp_b
        .sync
        .sync_fetch(
            &comp_b.context,
            &comp_b.source_hrn,
            DEFAULT_REF,
            NOW + 20,
            &policy,
        )
        .await
        .expect("b fetch v3");
    let staged_b3 = comp_b
        .store
        .staged_events(&key_b)
        .await
        .expect("b staged v3");
    let pulled_b3 = integrate_pull(
        &project_b,
        "alice",
        "personal-pull-b-3",
        &staged_b3,
        &mut state_b,
        NOW + 20,
    )
    .expect("b pull conflict");
    assert_eq!(pulled_b3.conflicted, vec!["TASK-1".to_string()]);
    let b_after = scan_local_tasks(&project_b).expect("b retained");
    assert_eq!(b_after["TASK-1"].content, task_md("Beta B-local"));
    assert!(
        pending_push(&project_b, &state_b)
            .expect("b pending")
            .is_empty(),
        "conflict-retained candidate must never be pushed"
    );
    let journal = pg_store
        .hosted_journal_page_after(&source_hrn("src-a").canonical(), DEFAULT_REF, 0, 100)
        .await
        .expect("journal after conflict");
    assert_eq!(journal.events.len(), 3);
    assert!(
        !journal.events[2]
            .kind()
            .content()
            .unwrap_or_default()
            .contains("Beta B-local"),
        "the retained candidate was published"
    );

    // Second space, homonymous item: own cursor and coverage.
    let mut state_b2 = PersonalSyncState::default();
    write_local_task(&dir_b2, &task_md("Other space"));
    let pushed_b2_space = push_pending(
        &comp_b2,
        &remote_b2,
        "alice",
        &project_b2,
        &mut state_b2,
        false,
    )
    .await
    .expect("b2 push");
    assert_eq!(
        pushed_b2_space.receipt.expect("b2 receipt")["sequences"],
        json!([1])
    );
    let status_b = status_json(
        &*comp_b.store,
        &remote_b,
        Some(&project_b),
        &state_b,
        NOW + 30,
    )
    .await
    .expect("b status");
    let status_b2 = status_json(
        &*comp_b2.store,
        &remote_b2,
        Some(&project_b2),
        &state_b2,
        NOW + 30,
    )
    .await
    .expect("b2 status");
    assert_eq!(
        status_b["sourceHrn"],
        json!(source_hrn("src-a").canonical())
    );
    assert_eq!(
        status_b2["sourceHrn"],
        json!(source_hrn("src-b").canonical())
    );
    assert_eq!(status_b["cursorSequence"], json!(3));
    assert_eq!(
        status_b2["cursorSequence"],
        json!(0),
        "push does not move the fetch cursor"
    );
    assert_eq!(status_b["conflicted"], json!(["TASK-1"]));
    assert_eq!(status_b2["ahead"], json!([]));
    let _ = std::fs::remove_dir_all(&root);
}
