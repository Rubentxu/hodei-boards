//! Competition journey for the hosted PostgreSQL contract (HDB-194).
//!
//! Two transactions race for the same revision: both operations are
//! prepared against the same CAS base, the first confirmation wins
//! and advances the confirmed head, and the second loses with
//! `StaleRef` without overwriting the winner. Once the loser is
//! retired, a successor writer fences the predecessor: the fenced
//! writer can neither prepare nor confirm, and a divergent second
//! confirmation of the same key loses with `InvalidTransition`
//! while an identical replay returns the stored record unchanged.
//! This pins the fence, CAS and no-overwrite behaviour through the
//! public `OperationStore` API before the PostgreSQL persistence
//! is separated from its queries.
//!
//! The real PostgreSQL journey needs `HDB29_TEST_DATABASE_URL`
//! pointing at an empty database. Without that variable (or the
//! `hosted-postgres` feature) the journey is pinned against the
//! in-memory contract the shared suite already runs, and the
//! PostgreSQL leg declares NOT_RUN instead of pretending to run.

mod common;

use common::{confirm, prepare, source, REF};
use hodei_boards_store::{
    OpStoreError, OperationState, OperationStore, SourceProfile, SqliteOperationStore,
};

async fn run_competition_journey(store: &dyn OperationStore) {
    let src = source("compete-hdb194");
    let lease = store
        .acquire_writer(&src, REF, "writer-a", None, 0)
        .await
        .expect("acquire first writer");
    assert_eq!(lease.generation, 1);

    // Two transactions prepared against the same revision: neither
    // the head nor any confirmed commit exists yet, so both carry
    // the same explicit CAS base (none).
    let rec_a = store
        .prepare_and_enqueue_audit(
            prepare(
                "op194-a",
                &src,
                b"payload-a",
                "writer-a",
                1,
                None,
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect("prepare first transaction");
    let rec_b = store
        .prepare_and_enqueue_audit(
            prepare(
                "op194-b",
                &src,
                b"payload-b",
                "writer-a",
                1,
                None,
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect("prepare second transaction");
    assert_eq!(rec_a.state, OperationState::Prepared);
    assert_eq!(rec_b.state, OperationState::Prepared);

    // The first transaction wins the revision and advances the head.
    let confirmed_a = store
        .confirm_and_enqueue_audit(
            confirm("op194-a", "writer-a", 1, "c194-a", "r194-a", None),
            None,
        )
        .await
        .expect("first confirmation wins the revision");
    assert_eq!(confirmed_a.state, OperationState::Confirmed);
    assert_eq!(
        store
            .confirmed_head(&src, REF)
            .await
            .expect("head after win"),
        Some("r194-a".to_string())
    );

    // The second transaction, still based on the same revision,
    // loses with StaleRef and overwrites nothing: its record stays
    // prepared and the confirmed head does not move.
    let err = store
        .confirm_and_enqueue_audit(
            confirm("op194-b", "writer-a", 1, "c194-b", "r194-b", None),
            None,
        )
        .await
        .expect_err("second confirmation on the same revision must lose");
    assert!(
        matches!(err, OpStoreError::StaleRef { ref current } if current.as_deref() == Some("r194-a")),
        "unexpected: {err:?}"
    );
    let still_b = store
        .get("op194-b")
        .await
        .expect("get losing transaction")
        .expect("losing transaction exists");
    assert_eq!(still_b.state, OperationState::Prepared);
    assert_eq!(still_b.confirmed_commit, None);
    assert_eq!(still_b.confirmed_ref_value, None);
    assert_eq!(
        store
            .confirmed_head(&src, REF)
            .await
            .expect("head after loss"),
        Some("r194-a".to_string()),
        "losing transaction must not overwrite the winner head"
    );

    // Retire the loser so no unresolved effect blocks succession.
    let failed_b = store
        .fail("op194-b", "writer-a", 1, "lost the revision race")
        .await
        .expect("fail losing transaction");
    assert_eq!(failed_b.state, OperationState::Failed);

    // The successor takes generation 2 and fences the predecessor.
    let lease2 = store
        .acquire_writer(&src, REF, "writer-b", Some(lease.clone()), 0)
        .await
        .expect("successor acquire");
    assert_eq!(lease2.generation, 2);
    assert_eq!(lease2.writer_id, "writer-b");

    // The fenced writer cannot prepare a new operation, and the
    // refused prepare stores nothing at all.
    let err = store
        .prepare_and_enqueue_audit(
            prepare(
                "op194-stale",
                &src,
                b"stale-payload",
                "writer-a",
                1,
                Some("r194-a"),
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect_err("fenced writer prepare must fail");
    assert!(
        matches!(
            err,
            OpStoreError::StaleGeneration {
                current: 2,
                presented: 1
            }
        ),
        "unexpected: {err:?}"
    );
    assert!(
        store
            .get("op194-stale")
            .await
            .expect("get fenced prepare")
            .is_none(),
        "fenced prepare stores no operation"
    );

    // Nor can the fenced writer confirm the successor operation:
    // it stays prepared and the head does not move.
    store
        .prepare_and_enqueue_audit(
            prepare(
                "op194-c",
                &src,
                b"payload-c",
                "writer-b",
                2,
                Some("r194-a"),
                SourceProfile::ExternalRemote,
            ),
            None,
        )
        .await
        .expect("prepare successor operation");
    let err = store
        .confirm_and_enqueue_audit(
            confirm("op194-c", "writer-a", 1, "c194-c", "r194-c", Some("r194-a")),
            None,
        )
        .await
        .expect_err("fenced writer confirm must fail");
    assert!(
        matches!(
            err,
            OpStoreError::StaleGeneration {
                current: 2,
                presented: 1
            }
        ),
        "unexpected: {err:?}"
    );
    let still_c = store
        .get("op194-c")
        .await
        .expect("get successor operation")
        .expect("successor operation exists");
    assert_eq!(still_c.state, OperationState::Prepared);
    assert_eq!(
        store
            .confirmed_head(&src, REF)
            .await
            .expect("head after fenced confirm"),
        Some("r194-a".to_string()),
        "fenced confirm must not move the head"
    );

    // The rightful writer confirms against the current head.
    let confirmed_c = store
        .confirm_and_enqueue_audit(
            confirm("op194-c", "writer-b", 2, "c194-c", "r194-c", Some("r194-a")),
            None,
        )
        .await
        .expect("confirm successor operation");
    assert_eq!(confirmed_c.state, OperationState::Confirmed);
    assert_eq!(
        store
            .confirmed_head(&src, REF)
            .await
            .expect("head after confirm"),
        Some("r194-c".to_string())
    );

    // A divergent second confirmation of the same key is a second
    // transaction racing the recorded outcome: it loses and the
    // stored record, its receipt and the head stay untouched.
    let err = store
        .confirm_and_enqueue_audit(
            confirm(
                "op194-c",
                "writer-b",
                2,
                "c194-c2",
                "r194-c2",
                Some("r194-a"),
            ),
            None,
        )
        .await
        .expect_err("divergent re-confirmation must fail");
    assert!(
        matches!(
            err,
            OpStoreError::InvalidTransition {
                ref key,
                state: OperationState::Confirmed
            } if key == "op194-c"
        ),
        "unexpected: {err:?}"
    );
    let stored_c = store
        .get("op194-c")
        .await
        .expect("get after divergent confirm")
        .expect("confirmed operation exists");
    assert_eq!(
        stored_c, confirmed_c,
        "divergent confirm overwrites nothing"
    );
    assert_eq!(
        store
            .confirmed_head(&src, REF)
            .await
            .expect("head after divergent confirm"),
        Some("r194-c".to_string())
    );
    let receipt_c = store.receipt("op194-c").await.expect("receipt after race");
    assert_eq!(receipt_c.state, OperationState::Confirmed);
    assert_eq!(receipt_c.confirmed_commit.as_deref(), Some("c194-c"));
    assert_eq!(receipt_c.confirmed_ref_value.as_deref(), Some("r194-c"));

    // An identical re-confirmation replays the stored record.
    let replay_c = store
        .confirm_and_enqueue_audit(
            confirm("op194-c", "writer-b", 2, "c194-c", "r194-c", Some("r194-a")),
            None,
        )
        .await
        .expect("identical confirm replay");
    assert_eq!(replay_c, confirmed_c);

    assert!(
        store
            .unresolved(&src, REF)
            .await
            .expect("unresolved after journey")
            .is_empty(),
        "no unresolved effect survives the race"
    );
}

#[tokio::test]
async fn competition_journey_on_in_memory_contract() {
    let store = SqliteOperationStore::in_memory().expect("in-memory store");
    run_competition_journey(&store).await;
}

#[cfg(feature = "hosted-postgres")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgres_competition_journey_when_url_present() {
    use hodei_boards_store::PgOperationStore;

    let Ok(url) = std::env::var("HDB29_TEST_DATABASE_URL") else {
        eprintln!("NOT_RUN postgres_competition_journey: HDB29_TEST_DATABASE_URL unset");
        return;
    };
    let pool = sqlx::PgPool::connect(&url)
        .await
        .expect("connect test pool");
    // The journey assumes an empty store; drop leftovers from a
    // previous aborted run against the same database.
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
    let store = PgOperationStore::from_pool(pool)
        .await
        .expect("pg competition store");
    run_competition_journey(&store).await;
}
