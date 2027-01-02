//! Hosted journal page contract (HDB-388): durable incremental
//! pages from PostgreSQL with a concurrent writer, rollback
//! invisibility, foreign-cursor refusal and retention expiry.
//!
//! Requires `HDB22_TEST_DATABASE_URL` pointing at an empty
//! database on a real PostgreSQL instance (the same ephemeral
//! `initdb` provisioning as the other hosted suites). Without the
//! variable the test fails loudly instead of passing vacuously.
//! One sequential test drives every phase against the shared
//! database, like the sibling hosted suites.

#![cfg(feature = "hosted-postgres")]

use std::collections::HashSet;
use std::sync::Arc;

use hodei_boards_core::RemoteEventKind;
use hodei_boards_store::{
    payload_hash, ConfirmOperation, HostedJournalEventInput, HostedJournalEventKind, OpStoreError,
    OperationState, OperationStore, PgOperationStore, PrepareOperation, SourceProfile,
};

const SRC: &str = "hrn:hodei:boards:global:acme:BacklogSource/hdb388-journal";
const OTHER_SRC: &str = "hrn:hodei:boards:global:globex:BacklogSource/hdb388-journal";
const RETAINED_SRC: &str = "hrn:hodei:boards:global:acme:BacklogSource/hdb388-retention";
const REF: &str = "refs/heads/main";
const OTHER_REF: &str = "refs/heads/other";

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

fn tombstone(item_id: &str) -> HostedJournalEventInput {
    HostedJournalEventInput {
        item_id: item_id.to_string(),
        kind: HostedJournalEventKind::Tombstone,
    }
}

/// Follows next cursors from `cursor` to exhaustion, returning
/// every sequence served, in serving order.
async fn drain_sequences(
    store: &PgOperationStore,
    source: &str,
    cursor: Option<String>,
    limit: usize,
) -> Vec<u64> {
    let mut seen = Vec::new();
    let mut cursor = cursor;
    loop {
        let page = store
            .hosted_journal_page(source, REF, cursor.as_deref(), limit)
            .await
            .expect("drain page");
        seen.extend(page.events.iter().map(|event| event.sequence()));
        // An empty page may still carry the head cursor (F3):
        // exhaustion is the empty page, not a missing cursor.
        if page.events.is_empty() {
            return seen;
        }
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => return seen,
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hosted_journal_pages_are_ordered_durable_and_scope_bound() {
    let url = test_database_url();
    let pool = fresh_pool(&url).await;
    let version: String = sqlx::query_scalar("SHOW server_version")
        .fetch_one(&pool)
        .await
        .expect("server version");
    assert!(!version.is_empty(), "real PostgreSQL expected");
    let store = Arc::new(
        PgOperationStore::from_pool(pool.clone())
            .await
            .expect("pg store"),
    );

    // Phase 1 (AC1): ordered keyset pagination over adds, a change
    // and a removal, with no repeated sequence across pages.
    let first = store
        .append_hosted_journal_events(SRC, REF, &[upsert("HDB-1", "one"), upsert("HDB-2", "two")])
        .await
        .expect("append first batch");
    assert_eq!(first, vec![1, 2]);
    let second = store
        .append_hosted_journal_events(SRC, REF, &[tombstone("HDB-1"), upsert("HDB-3", "three")])
        .await
        .expect("append second batch");
    assert_eq!(second, vec![3, 4]);

    let page1 = store
        .hosted_journal_page(SRC, REF, None, 2)
        .await
        .expect("page 1");
    assert_eq!(
        page1
            .events
            .iter()
            .map(|e| e.sequence())
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(page1.earliest_available, 1);
    assert_eq!(
        page1.events[0].kind(),
        &RemoteEventKind::Upsert {
            content: "one".to_string()
        }
    );
    let page2 = store
        .hosted_journal_page(SRC, REF, page1.next_cursor.as_deref(), 2)
        .await
        .expect("page 2");
    assert_eq!(
        page2
            .events
            .iter()
            .map(|e| e.sequence())
            .collect::<Vec<_>>(),
        vec![3, 4]
    );
    assert_eq!(page2.events[0].kind(), &RemoteEventKind::Tombstone);
    let page3 = store
        .hosted_journal_page(SRC, REF, page2.next_cursor.as_deref(), 2)
        .await
        .expect("page 3");
    assert!(page3.events.is_empty());
    // F3: an empty page at the head keeps a resumable head
    // cursor instead of discarding the caller's position.
    let head_cursor = page3
        .next_cursor
        .clone()
        .expect("empty page at head issues the head cursor");
    assert!(
        head_cursor.starts_with("v1.4."),
        "head cursor names the last sequence: {head_cursor}"
    );
    let page3_again = store
        .hosted_journal_page(SRC, REF, Some(&head_cursor), 2)
        .await
        .expect("head cursor resumes");
    assert!(page3_again.events.is_empty());
    assert_eq!(
        page3_again.next_cursor.as_deref(),
        Some(head_cursor.as_str())
    );
    assert_eq!(
        drain_sequences(&store, SRC, None, 3).await,
        vec![1, 2, 3, 4]
    );

    // Phase 2 (AC1): concurrent writers on independent pools.
    // Every assigned sequence is unique and contiguous, and a
    // full drain afterwards serves each sequence exactly once.
    let pool_b = sqlx::PgPool::connect(&url)
        .await
        .expect("connect second test pool");
    let store_b = Arc::new(
        PgOperationStore::from_pool(pool_b)
            .await
            .expect("pg store B"),
    );
    let mut handles = Vec::new();
    for worker in 0..8u64 {
        let store = if worker % 2 == 0 {
            store.clone()
        } else {
            store_b.clone()
        };
        handles.push(tokio::spawn(async move {
            let mut mine = Vec::new();
            for step in 0..5u64 {
                let item = format!("HDB-C{worker}-{step}");
                let assigned = store
                    .append_hosted_journal_events(
                        SRC,
                        REF,
                        &[upsert(&item, &format!("body-{worker}-{step}"))],
                    )
                    .await
                    .expect("concurrent append");
                mine.extend(assigned);
            }
            mine
        }));
    }
    let mut assigned = Vec::new();
    for handle in handles {
        assigned.extend(handle.await.expect("writer task"));
    }
    assigned.sort_unstable();
    assert_eq!(assigned, (5..=44).collect::<Vec<_>>());
    let drained = drain_sequences(&store, SRC, None, 7).await;
    assert_eq!(drained, (1..=44).collect::<Vec<_>>());
    let unique: HashSet<u64> = drained.iter().copied().collect();
    assert_eq!(unique.len(), drained.len(), "no sequence served twice");

    // Phase 3 (AC1): a publication rolled back on a raw
    // transaction publishes nothing and consumes no sequence.
    let mut tx = pool.begin().await.expect("begin ghost tx");
    sqlx::query(
        "INSERT INTO hosted_journal_counters (source_key, ref_name, last_sequence) \
         VALUES ($1, $2, 0) ON CONFLICT (source_key, ref_name) DO NOTHING",
    )
    .bind(SRC)
    .bind(REF)
    .execute(&mut *tx)
    .await
    .expect("ensure counter");
    let ghost_last: i64 = sqlx::query_scalar(
        "SELECT last_sequence FROM hosted_journal_counters \
         WHERE source_key = $1 AND ref_name = $2 FOR UPDATE",
    )
    .bind(SRC)
    .bind(REF)
    .fetch_one(&mut *tx)
    .await
    .expect("lock counter");
    let ghost_sequence = ghost_last + 1;
    sqlx::query(
        "UPDATE hosted_journal_counters SET last_sequence = $3 \
         WHERE source_key = $1 AND ref_name = $2",
    )
    .bind(SRC)
    .bind(REF)
    .bind(ghost_sequence)
    .execute(&mut *tx)
    .await
    .expect("advance counter in ghost tx");
    sqlx::query(
        "INSERT INTO hosted_journal_events \
         (source_key, ref_name, sequence, item_id, kind, content) \
         VALUES ($1, $2, $3, 'HDB-GHOST', 'upsert', 'ghost')",
    )
    .bind(SRC)
    .bind(REF)
    .bind(ghost_sequence)
    .execute(&mut *tx)
    .await
    .expect("insert ghost event");
    tx.rollback().await.expect("rollback ghost tx");

    let real = store
        .append_hosted_journal_events(SRC, REF, &[upsert("HDB-5", "five")])
        .await
        .expect("append after rollback");
    assert_eq!(real, vec![ghost_sequence as u64]);
    let after_ghost = drain_sequences(&store, SRC, None, 100).await;
    assert_eq!(after_ghost, (1..=45).collect::<Vec<_>>());
    let tail = store
        .hosted_journal_page(SRC, REF, None, 100)
        .await
        .expect("full page after rollback");
    assert!(
        tail.events
            .iter()
            .all(|event| event.item_id() != "HDB-GHOST"),
        "rolled-back event must never be served: {:?}",
        tail.events
    );
    // F3: resuming from the pre-concurrency head cursor serves
    // every later sequence exactly once — nothing lost, nothing
    // repeated from before the head.
    let resumed = store
        .hosted_journal_page(SRC, REF, Some(&head_cursor), 100)
        .await
        .expect("resume from head cursor");
    assert_eq!(
        resumed
            .events
            .iter()
            .map(|event| event.sequence())
            .collect::<Vec<_>>(),
        (5..=45).collect::<Vec<_>>()
    );

    // Phase 4 (AC2): a cursor minted for one scope fails against
    // another source, another ref, or after tampering — uniformly,
    // without naming any resource in the error.
    let minted = store
        .hosted_journal_page(SRC, REF, None, 2)
        .await
        .expect("mint cursor")
        .next_cursor
        .expect("cursor after page 1");
    for (source, reference) in [(OTHER_SRC, REF), (SRC, OTHER_REF)] {
        let refused = store
            .hosted_journal_page(source, reference, Some(&minted), 2)
            .await
            .expect_err("foreign cursor must refuse");
        assert!(
            matches!(refused, OpStoreError::InvalidJournalCursor),
            "foreign cursor error: {refused:?}"
        );
        let rendered = refused.to_string();
        assert!(
            !rendered.contains("acme")
                && !rendered.contains("globex")
                && !rendered.contains("HDB-")
                && !rendered.contains("refs/heads"),
            "foreign cursor error leaks scope details: {rendered}"
        );
    }
    let tampered = minted.replacen(".2.", ".3.", 1);
    let refused = store
        .hosted_journal_page(SRC, REF, Some(&tampered), 2)
        .await
        .expect_err("tampered cursor must refuse");
    assert!(matches!(refused, OpStoreError::InvalidJournalCursor));
    // F1(a): a token forged by recomputing the plain unkeyed
    // `sha256(source|ref|seq)` — the pre-keying format — from the
    // public scope names alone must not validate.
    let unkeyed = payload_hash(format!("{SRC}|{REF}|2").as_bytes());
    let forged = format!("v1.2.{unkeyed}");
    let refused = store
        .hosted_journal_page(SRC, REF, Some(&forged), 2)
        .await
        .expect_err("unkeyed forged cursor must refuse");
    assert!(
        matches!(refused, OpStoreError::InvalidJournalCursor),
        "unkeyed forgery error: {refused:?}"
    );
    // F1(b): a token minted by a store bound to another secret is
    // refused here, and vice versa. An empty secret binds nothing.
    let other_secret_store = PgOperationStore::from_pool(pool.clone())
        .await
        .expect("pg store with other secret")
        .with_journal_cursor_secret("other-process-cursor-secret")
        .expect("bind other secret");
    let refused = other_secret_store
        .hosted_journal_page(SRC, REF, Some(&minted), 2)
        .await
        .expect_err("foreign-secret cursor must refuse");
    assert!(
        matches!(refused, OpStoreError::InvalidJournalCursor),
        "foreign-secret cursor error: {refused:?}"
    );
    let foreign_minted = other_secret_store
        .hosted_journal_page(SRC, REF, None, 2)
        .await
        .expect("mint under other secret")
        .next_cursor
        .expect("cursor under other secret");
    let refused = store
        .hosted_journal_page(SRC, REF, Some(&foreign_minted), 2)
        .await
        .expect_err("cursor minted under other secret must refuse here");
    assert!(matches!(refused, OpStoreError::InvalidJournalCursor));
    let empty_secret = PgOperationStore::from_pool(pool.clone())
        .await
        .expect("pg store for empty secret")
        .with_journal_cursor_secret("");
    assert!(
        matches!(
            empty_secret,
            Err(OpStoreError::InvalidInput("journalCursorSecret"))
        ),
        "empty secret must refuse to bind"
    );
    // The foreign scope itself reads cleanly without a cursor:
    // the refusal leaked and consumed nothing.
    let foreign = store
        .hosted_journal_page(OTHER_SRC, REF, None, 10)
        .await
        .expect("foreign scope empty page");
    assert!(foreign.events.is_empty());
    assert_eq!(foreign.earliest_available, 1);

    // Phase 5 (AC2): a cursor behind the retained window requires
    // resync; the refused read discards nothing still retained,
    // and the boundary cursor (last purged sequence) still works.
    let retained = store
        .append_hosted_journal_events(
            RETAINED_SRC,
            REF,
            &[
                upsert("HDB-R1", "r1"),
                upsert("HDB-R2", "r2"),
                upsert("HDB-R3", "r3"),
                upsert("HDB-R4", "r4"),
                upsert("HDB-R5", "r5"),
            ],
        )
        .await
        .expect("append retained batch");
    assert_eq!(retained, vec![1, 2, 3, 4, 5]);
    let cursor_after_2 = store
        .hosted_journal_page(RETAINED_SRC, REF, None, 2)
        .await
        .expect("retained page 1")
        .next_cursor
        .expect("cursor after retained 2");
    let cursor_after_3 = store
        .hosted_journal_page(RETAINED_SRC, REF, None, 3)
        .await
        .expect("retained page 2")
        .next_cursor
        .expect("cursor after retained 3");
    sqlx::query(
        "DELETE FROM hosted_journal_events \
         WHERE source_key = $1 AND ref_name = $2 AND sequence <= 3",
    )
    .bind(RETAINED_SRC)
    .bind(REF)
    .execute(&pool)
    .await
    .expect("simulate retention purge");

    let expired = store
        .hosted_journal_page(RETAINED_SRC, REF, Some(&cursor_after_2), 10)
        .await
        .expect_err("cursor behind retention must refuse");
    assert!(
        matches!(
            expired,
            OpStoreError::JournalCursorExpired {
                earliest_available: 4
            }
        ),
        "expired cursor error: {expired:?}"
    );
    let boundary = store
        .hosted_journal_page(RETAINED_SRC, REF, Some(&cursor_after_3), 10)
        .await
        .expect("boundary cursor still resumes");
    assert_eq!(
        boundary
            .events
            .iter()
            .map(|e| e.sequence())
            .collect::<Vec<_>>(),
        vec![4, 5]
    );
    assert_eq!(boundary.earliest_available, 4);
    let retained_now = store
        .hosted_journal_page(RETAINED_SRC, REF, None, 10)
        .await
        .expect("retained events survive refused read");
    assert_eq!(
        retained_now
            .events
            .iter()
            .map(|e| e.sequence())
            .collect::<Vec<_>>(),
        vec![4, 5],
        "refused read must discard nothing pending"
    );
    let next = store
        .append_hosted_journal_events(RETAINED_SRC, REF, &[upsert("HDB-R6", "r6")])
        .await
        .expect("append after retention");
    assert_eq!(next, vec![6]);

    // Phase 6: publication and page bounds refuse before writing.
    let empty = store
        .append_hosted_journal_events(SRC, REF, &[])
        .await
        .expect_err("empty batch");
    assert!(matches!(empty, OpStoreError::InvalidInput(_)));
    let bad_item = store
        .append_hosted_journal_events(SRC, REF, &[upsert("bad id", "x")])
        .await
        .expect_err("bad item id");
    assert!(matches!(bad_item, OpStoreError::InvalidInput(_)));
    let zero_page = store
        .hosted_journal_page(SRC, REF, None, 0)
        .await
        .expect_err("zero page size");
    assert!(matches!(zero_page, OpStoreError::InvalidInput(_)));

    // Phase 7 (HDB-413): confirmation and hosted journal publication
    // commit together or not at all. A second store over the same
    // pool stands in for another authorized reader/process: what it
    // can page right after the receipt is the "reads without pull"
    // half of the contract.
    const ATOMIC_SRC: &str = "hrn:hodei:boards:global:acme:BacklogSource/hdb413-atomic";
    let other = PgOperationStore::from_pool(pool.clone())
        .await
        .expect("second pg store");
    let lease = store
        .acquire_writer(ATOMIC_SRC, REF, "writer-a", None, 9_999_999_999)
        .await
        .expect("acquire writer");
    let key = "op-atomic-1";
    store
        .prepare_and_enqueue_audit(
            PrepareOperation {
                idempotency_key: key.to_string(),
                source_key: ATOMIC_SRC.to_string(),
                ref_name: REF.to_string(),
                payload: b"body-1".to_vec(),
                profile: SourceProfile::ServiceManaged,
                expected_old_ref_value: None,
                writer_id: "writer-a".to_string(),
                generation: lease.generation,
            },
            None,
        )
        .await
        .expect("prepare atomic operation");
    let confirmation = |commit: &str, expected_old: Option<&str>| ConfirmOperation {
        idempotency_key: key.to_string(),
        writer_id: "writer-a".to_string(),
        generation: lease.generation,
        confirmed_commit: commit.to_string(),
        confirmed_ref_value: REF.to_string(),
        expected_old_ref_value: expected_old.map(str::to_string),
    };
    let batch = vec![upsert("HDB-A1", "alpha"), upsert("HDB-A2", "beta")];

    // A confirmation that fails inside the transaction publishes no
    // event and leaves no visible success behind.
    let stale = store
        .confirm_with_hosted_journal_events(
            confirmation("atomic-commit-1", Some("refs/heads/stale")),
            None,
            &batch,
        )
        .await
        .expect_err("stale confirmation must fail");
    assert!(matches!(stale, OpStoreError::StaleRef { .. }));
    let after_stale = store
        .get(key)
        .await
        .expect("read after stale")
        .expect("operation survives stale refusal");
    assert_eq!(after_stale.state, OperationState::Prepared);
    let empty_page = other
        .hosted_journal_page(ATOMIC_SRC, REF, None, 10)
        .await
        .expect("page after stale");
    assert!(empty_page.events.is_empty(), "failed tx publishes nothing");

    // An invalid event refuses before anything is written: the
    // operation stays prepared and the journal stays empty.
    let invalid = store
        .confirm_with_hosted_journal_events(
            confirmation("atomic-commit-1", None),
            None,
            &[upsert("bad id", "x")],
        )
        .await
        .expect_err("invalid event must fail");
    assert!(matches!(invalid, OpStoreError::InvalidInput(_)));
    let after_invalid = store
        .get(key)
        .await
        .expect("read after invalid")
        .expect("operation survives invalid event");
    assert_eq!(after_invalid.state, OperationState::Prepared);

    // Happy path: on receipt, another reader pages the new state
    // immediately, with no pull step in between.
    let (record, sequences) = store
        .confirm_with_hosted_journal_events(confirmation("atomic-commit-1", None), None, &batch)
        .await
        .expect("confirm and publish together");
    assert_eq!(record.state, OperationState::Confirmed);
    assert_eq!(sequences, vec![1, 2]);
    let receipt = store.receipt(key).await.expect("receipt after commit");
    assert_eq!(receipt.state, OperationState::Confirmed);
    assert_eq!(receipt.confirmed_commit.as_deref(), Some("atomic-commit-1"));
    let visible = other
        .hosted_journal_page(ATOMIC_SRC, REF, None, 10)
        .await
        .expect("other reader pages the commit");
    assert_eq!(
        visible
            .events
            .iter()
            .map(|event| event.sequence())
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(
        visible.events[0].kind().content(),
        Some("alpha"),
        "the other reader sees the published body without pulling"
    );

    // A retry after a crash past the commit returns the original
    // receipt and publishes nothing twice.
    let (replayed, replay_sequences) = store
        .confirm_with_hosted_journal_events(confirmation("atomic-commit-1", None), None, &batch)
        .await
        .expect("retry returns the original receipt");
    assert_eq!(replayed.idempotency_key, record.idempotency_key);
    assert_eq!(replayed.state, OperationState::Confirmed);
    assert_eq!(
        replayed.confirmed_commit, record.confirmed_commit,
        "the retry observes the original confirmation, not a new one"
    );
    assert!(
        replay_sequences.is_empty(),
        "a replay must not publish a duplicate event"
    );
    let after_replay = other
        .hosted_journal_page(ATOMIC_SRC, REF, None, 10)
        .await
        .expect("page after replay");
    assert_eq!(after_replay.events.len(), 2, "exactly one publication");

    // The same key with a different body fails and publishes nothing.
    let conflict = store
        .confirm_with_hosted_journal_events(
            confirmation("atomic-commit-2", None),
            None,
            &[upsert("HDB-A3", "gamma")],
        )
        .await
        .expect_err("same key, different body must fail");
    assert!(matches!(conflict, OpStoreError::InvalidTransition { .. }));
    let after_conflict = other
        .hosted_journal_page(ATOMIC_SRC, REF, None, 10)
        .await
        .expect("page after conflict");
    assert_eq!(after_conflict.events.len(), 2);
    let final_record = store
        .get(key)
        .await
        .expect("read after conflict")
        .expect("operation survives conflict");
    assert_eq!(
        final_record.confirmed_commit.as_deref(),
        Some("atomic-commit-1")
    );
}
