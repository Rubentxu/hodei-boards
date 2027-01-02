//! Hosted journal compaction contract (HDB-391): verified
//! checkpoints published only after their restoration checks
//! out, prefix purge of journal deltas with the sequence
//! counter never reset, and audit rows plus operation receipts
//! kept under their own retention.
//!
//! Requires `HDB22_TEST_DATABASE_URL` pointing at an empty
//! database on a real PostgreSQL instance (the same ephemeral
//! `initdb` provisioning as the other hosted suites). Without
//! the variable the test fails loudly instead of passing
//! vacuously. One sequential test drives every phase against
//! the shared database, like the sibling hosted suites.

#![cfg(feature = "hosted-postgres")]

use std::collections::BTreeMap;

use hodei_boards_core::RemoteEventKind;
use hodei_boards_store::{
    ActorProvenance, AuditOutboxEvent, ConfirmOperation, HostedJournalEventInput,
    HostedJournalEventKind, OpStoreError, OperationState, OperationStore, PgOperationStore,
    PrepareOperation, SourceProfile,
};

const SRC: &str = "hrn:hodei:boards:global:acme:BacklogSource/hdb391-compaction";
const RETAINED_SRC: &str = "hrn:hodei:boards:global:acme:BacklogSource/hdb391-retention";
const EMPTY_SRC: &str = "hrn:hodei:boards:global:acme:BacklogSource/hdb391-empty";
const REF: &str = "refs/heads/main";

fn test_database_url() -> String {
    std::env::var("HDB22_TEST_DATABASE_URL")
        .expect("HDB22_TEST_DATABASE_URL must point at a real empty PostgreSQL database")
}

async fn fresh_pool(url: &str) -> sqlx::PgPool {
    let pool = sqlx::PgPool::connect(url).await.expect("connect test pool");
    for table in [
        "hosted_journal_checkpoint_items",
        "hosted_journal_checkpoints",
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

fn audit(event_id: &str, op_key: &str, commit: &str) -> AuditOutboxEvent {
    AuditOutboxEvent {
        event_id: event_id.to_string(),
        operation_key: Some(op_key.to_string()),
        action: "hdb391.compact".to_string(),
        provenance: ActorProvenance::ExternalDeclared {
            declared_author: "hdb391-rehearsal".to_string(),
        },
        source_key: Some(SRC.to_string()),
        outcome: "confirmed".to_string(),
        confirmed_commit: Some(commit.to_string()),
        confirmed_ref_value: Some(REF.to_string()),
    }
}

/// Drains every retained event after `after` through numeric
/// pages, returning (sequence, item, kind, content) rows and
/// the earliest retained sequence reported along the way.
async fn drain_after(
    store: &PgOperationStore,
    source: &str,
    after: u64,
) -> (Vec<(u64, String, RemoteEventKind)>, u64) {
    let mut rows = Vec::new();
    let mut cursor = after;
    loop {
        let page = store
            .hosted_journal_page_after(source, REF, cursor, 2)
            .await
            .expect("drain page");
        if page.events.is_empty() {
            return (rows, page.earliest_available);
        }
        for event in &page.events {
            rows.push((
                event.sequence(),
                event.item_id().to_string(),
                event.kind().clone(),
            ));
            cursor = event.sequence();
        }
    }
}

fn fold(rows: &[(u64, String, RemoteEventKind)], state: &mut BTreeMap<String, String>) {
    for (_, item_id, kind) in rows {
        match kind {
            RemoteEventKind::Upsert { content } => {
                state.insert(item_id.clone(), content.clone());
            }
            RemoteEventKind::Tombstone => {
                state.remove(item_id);
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn journal_compaction_publishes_only_verified_cuts() {
    let url = test_database_url();
    let pool = fresh_pool(&url).await;
    let version: String = sqlx::query_scalar("SHOW server_version")
        .fetch_one(&pool)
        .await
        .expect("server version");
    assert!(!version.is_empty(), "real PostgreSQL expected");
    let store = PgOperationStore::from_pool(pool.clone())
        .await
        .expect("pg store");

    // Phase 1 (AC1): publish a verified checkpoint at seq 3 and
    // purge exactly its prefix; checkpoint + retained deltas
    // rebuild the full-log head state with identical identity
    // and content.
    let first = store
        .append_hosted_journal_events(SRC, REF, &[upsert("HDB-1", "one"), upsert("HDB-2", "two")])
        .await
        .expect("append first batch");
    assert_eq!(first, vec![1, 2]);
    let second = store
        .append_hosted_journal_events(
            SRC,
            REF,
            &[
                upsert("HDB-1", "one-v2"),
                tombstone("HDB-2"),
                upsert("HDB-3", "three"),
            ],
        )
        .await
        .expect("append second batch");
    assert_eq!(second, vec![3, 4, 5]);
    let mut expected_full: BTreeMap<String, String> = BTreeMap::new();
    expected_full.insert("HDB-1".to_string(), "one-v2".to_string());
    expected_full.insert("HDB-3".to_string(), "three".to_string());

    assert!(
        store
            .published_hosted_journal_checkpoint(SRC, REF)
            .await
            .expect("published before compaction")
            .is_none(),
        "no cut is published before the first compaction"
    );
    let prepared = store
        .prepare_hosted_journal_checkpoint(SRC, REF, Some(3))
        .await
        .expect("prepare checkpoint 3");
    assert_eq!(prepared.sequence, 3);
    assert!(!prepared.published);
    assert_eq!(
        prepared.item_count, 2,
        "HDB-1 at one-v2 plus HDB-2 still live"
    );

    let report = store
        .publish_hosted_journal_checkpoint(SRC, REF, 3)
        .await
        .expect("publish checkpoint 3");
    assert_eq!(report.checkpoint_sequence, 3);
    assert_eq!(report.state_hash, prepared.state_hash);
    assert_eq!(report.purged_events, 3);
    assert_eq!(report.earliest_available, 4);
    assert_eq!(report.head, 5);

    let published = store
        .published_hosted_journal_checkpoint(SRC, REF)
        .await
        .expect("published after publish")
        .expect("a published cut exists");
    assert_eq!(published.sequence, 3);
    assert_eq!(published.state_hash, prepared.state_hash);
    assert_eq!(
        published.items.len(),
        2,
        "checkpoint holds the replica state at the cut"
    );

    let (retained, earliest) = drain_after(&store, SRC, 0).await;
    assert_eq!(earliest, 4, "the retained window starts after the cut");
    assert_eq!(
        retained.iter().map(|row| row.0).collect::<Vec<_>>(),
        vec![4, 5],
        "exactly the post-cut deltas survive"
    );
    let mut restored: BTreeMap<String, String> = published
        .items
        .iter()
        .map(|item| (item.item_id.clone(), item.content.clone()))
        .collect();
    fold(&retained, &mut restored);
    assert_eq!(
        restored, expected_full,
        "checkpoint plus deltas rebuild the same replica"
    );

    // The counter row is never reset: the next publication
    // continues at head + 1 instead of reissuing a purged
    // sequence.
    let sixth = store
        .append_hosted_journal_events(SRC, REF, &[upsert("HDB-4", "four")])
        .await
        .expect("append after purge");
    assert_eq!(sixth, vec![6], "sequences continue past the purge");
    expected_full.insert("HDB-4".to_string(), "four".to_string());

    // Phase 2 (AC2): interrupting between prepare and publish
    // keeps the last valid cut and every retained event.
    let prepared6 = store
        .prepare_hosted_journal_checkpoint(SRC, REF, Some(6))
        .await
        .expect("prepare checkpoint 6");
    assert_eq!(prepared6.sequence, 6);
    let still_published = store
        .published_hosted_journal_checkpoint(SRC, REF)
        .await
        .expect("published after interrupted compaction")
        .expect("previous cut survives");
    assert_eq!(
        still_published.sequence, 3,
        "interruption keeps the last valid cut"
    );
    let (intact, intact_earliest) = drain_after(&store, SRC, 0).await;
    assert_eq!(intact_earliest, 4, "the floor did not move");
    assert_eq!(
        intact.iter().map(|row| row.0).collect::<Vec<_>>(),
        vec![4, 5, 6],
        "no event was deleted by the interrupted compaction"
    );

    let report6 = store
        .publish_hosted_journal_checkpoint(SRC, REF, 6)
        .await
        .expect("publish checkpoint 6");
    assert_eq!(report6.purged_events, 3);
    assert_eq!(report6.earliest_available, 7);
    assert_eq!(report6.head, 6);
    let at_head = store
        .published_hosted_journal_checkpoint(SRC, REF)
        .await
        .expect("published at head")
        .expect("head cut published");
    assert_eq!(at_head.sequence, 6);
    let at_head_state: BTreeMap<String, String> = at_head
        .items
        .iter()
        .map(|item| (item.item_id.clone(), item.content.clone()))
        .collect();
    assert_eq!(at_head_state, expected_full);
    let (none_left, empty_earliest) = drain_after(&store, SRC, 0).await;
    assert!(none_left.is_empty(), "purge to the head retains nothing");
    assert_eq!(
        empty_earliest, 7,
        "earliest is head + 1 with an empty window"
    );

    // Phase 3: a checkpoint whose stored state no longer
    // verifies refuses to publish and changes nothing; fixing
    // the row lets the same publish succeed, and re-publishing
    // the current cut is idempotent.
    let seventh = store
        .append_hosted_journal_events(
            SRC,
            REF,
            &[upsert("HDB-5", "five"), upsert("HDB-1", "one-v3")],
        )
        .await
        .expect("append after head purge");
    assert_eq!(seventh, vec![7, 8]);
    let prepared8 = store
        .prepare_hosted_journal_checkpoint(SRC, REF, Some(8))
        .await
        .expect("prepare checkpoint 8");
    assert_eq!(prepared8.item_count, 4);
    sqlx::query(
        "UPDATE hosted_journal_checkpoint_items SET content = 'tampered' \
         WHERE source_key = $1 AND ref_name = $2 AND checkpoint_sequence = 8 AND item_id = 'HDB-5'",
    )
    .bind(SRC)
    .bind(REF)
    .execute(&pool)
    .await
    .expect("tamper checkpoint item");
    let refused = store
        .publish_hosted_journal_checkpoint(SRC, REF, 8)
        .await
        .expect_err("tampered checkpoint must refuse to publish");
    assert!(
        matches!(
            refused,
            OpStoreError::JournalCheckpointVerificationFailed { sequence: 8, .. }
        ),
        "refusal is the typed verification failure, got {refused:?}"
    );
    let after_refusal = store
        .published_hosted_journal_checkpoint(SRC, REF)
        .await
        .expect("published after refusal")
        .expect("previous cut still published");
    assert_eq!(
        after_refusal.sequence, 6,
        "a refused publish keeps the last valid cut"
    );
    let (kept, kept_earliest) = drain_after(&store, SRC, 0).await;
    assert_eq!(kept_earliest, 7);
    assert_eq!(
        kept.iter().map(|row| row.0).collect::<Vec<_>>(),
        vec![7, 8],
        "a refused publish deletes nothing"
    );
    sqlx::query(
        "UPDATE hosted_journal_checkpoint_items SET content = 'five' \
         WHERE source_key = $1 AND ref_name = $2 AND checkpoint_sequence = 8 AND item_id = 'HDB-5'",
    )
    .bind(SRC)
    .bind(REF)
    .execute(&pool)
    .await
    .expect("restore checkpoint item");
    let report8 = store
        .publish_hosted_journal_checkpoint(SRC, REF, 8)
        .await
        .expect("publish checkpoint 8 after repair");
    assert_eq!(report8.purged_events, 2);
    assert_eq!(report8.earliest_available, 9);
    let republished = store
        .publish_hosted_journal_checkpoint(SRC, REF, 8)
        .await
        .expect("re-publish is idempotent");
    assert_eq!(republished.purged_events, 0);
    assert_eq!(republished.earliest_available, 9);

    // Phase 4 (AC2): receipts and pendings outlive the purge of
    // their journal events, and audit retention is separate:
    // compaction deletes no operation or audit row.
    let lease = store
        .acquire_writer(SRC, REF, "writer-a", None, 9_999_999_999)
        .await
        .expect("acquire writer");
    let key = "op-compact-1";
    store
        .prepare_and_enqueue_audit(
            PrepareOperation {
                idempotency_key: key.to_string(),
                source_key: SRC.to_string(),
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
        .expect("prepare compaction operation");
    // (The still-prepared pending operation is prepared further
    // below, once the first confirmation has moved the head.)
    let confirmation = ConfirmOperation {
        idempotency_key: key.to_string(),
        writer_id: "writer-a".to_string(),
        generation: lease.generation,
        confirmed_commit: "compact-commit-1".to_string(),
        confirmed_ref_value: REF.to_string(),
        expected_old_ref_value: None,
    };
    let (record, sequences) = store
        .confirm_with_hosted_journal_events(
            confirmation.clone(),
            Some(audit("evt-compact-1", key, "compact-commit-1")),
            &[upsert("HDB-9", "nine")],
        )
        .await
        .expect("confirm and publish together");
    assert_eq!(record.state, OperationState::Confirmed);
    assert_eq!(sequences, vec![9]);
    // A second, still-prepared operation stands in for a local
    // pending that must survive compaction untouched. It is
    // prepared against the head the first confirmation left.
    store
        .prepare_and_enqueue_audit(
            PrepareOperation {
                idempotency_key: "op-compact-pending".to_string(),
                source_key: SRC.to_string(),
                ref_name: REF.to_string(),
                payload: b"body-pending".to_vec(),
                profile: SourceProfile::ServiceManaged,
                expected_old_ref_value: Some(REF.to_string()),
                writer_id: "writer-a".to_string(),
                generation: lease.generation,
            },
            None,
        )
        .await
        .expect("prepare pending operation");

    let audit_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox WHERE source_key = $1")
            .bind(SRC)
            .fetch_one(&pool)
            .await
            .expect("count audit before compaction");
    assert_eq!(audit_before, 1, "the confirmation enqueued one audit row");

    let compacted = store
        .compact_hosted_journal(SRC, REF, None)
        .await
        .expect("compact to head");
    assert_eq!(compacted.checkpoint_sequence, 9);
    assert_eq!(compacted.purged_events, 1, "only the seq-9 delta is purged");
    assert_eq!(compacted.earliest_available, 10);
    assert_eq!(compacted.head, 9);

    let audit_after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_outbox WHERE source_key = $1")
            .bind(SRC)
            .fetch_one(&pool)
            .await
            .expect("count audit after compaction");
    assert_eq!(
        audit_after, audit_before,
        "compaction never touches audit rows"
    );

    let (replayed, replay_sequences) = store
        .confirm_with_hosted_journal_events(confirmation, None, &[upsert("HDB-9", "nine")])
        .await
        .expect("old receipt still replays after its events were purged");
    assert_eq!(replayed.confirmed_commit, record.confirmed_commit);
    assert!(
        replay_sequences.is_empty(),
        "the replay publishes no duplicate event"
    );
    let receipt = store.receipt(key).await.expect("receipt after purge");
    assert_eq!(receipt.state, OperationState::Confirmed);
    let pending = store
        .get("op-compact-pending")
        .await
        .expect("read pending after purge")
        .expect("pending operation survives compaction");
    assert_eq!(pending.state, OperationState::Prepared);

    // The pending operation still confirms afterwards, and its
    // event continues the sequence past the purged head.
    let (pending_record, pending_sequences) = store
        .confirm_with_hosted_journal_events(
            ConfirmOperation {
                idempotency_key: "op-compact-pending".to_string(),
                writer_id: "writer-a".to_string(),
                generation: lease.generation,
                confirmed_commit: "compact-commit-2".to_string(),
                confirmed_ref_value: REF.to_string(),
                expected_old_ref_value: Some(REF.to_string()),
            },
            None,
            &[upsert("HDB-10", "ten")],
        )
        .await
        .expect("pending confirms after compaction");
    assert_eq!(pending_record.state, OperationState::Confirmed);
    assert_eq!(
        pending_sequences,
        vec![10],
        "the counter never went backwards"
    );

    // Phase 5: retention expiry is typed and destructive-free,
    // and the floor boundary itself still resumes.
    let retained_first = store
        .append_hosted_journal_events(
            RETAINED_SRC,
            REF,
            &[upsert("HDB-R1", "r-one"), upsert("HDB-R2", "r-two")],
        )
        .await
        .expect("append retained batch");
    assert_eq!(retained_first, vec![1, 2]);
    let first_page = store
        .hosted_journal_page(RETAINED_SRC, REF, None, 1)
        .await
        .expect("first retained page");
    let old_cursor = first_page.next_cursor.expect("cursor at seq 1");
    store
        .append_hosted_journal_events(RETAINED_SRC, REF, &[upsert("HDB-R3", "r-three")])
        .await
        .expect("append retained tail");
    let retained_report = store
        .compact_hosted_journal(RETAINED_SRC, REF, Some(3))
        .await
        .expect("compact retained scope to head");
    assert_eq!(retained_report.purged_events, 3);
    assert_eq!(retained_report.earliest_available, 4);
    let expired = store
        .hosted_journal_page(RETAINED_SRC, REF, Some(&old_cursor), 10)
        .await
        .expect_err("cursor behind the floor must expire");
    assert!(
        matches!(
            expired,
            OpStoreError::JournalCursorExpired {
                earliest_available: 4
            }
        ),
        "expiry reports the retained floor, got {expired:?}"
    );
    let at_floor = store
        .hosted_journal_page_after(RETAINED_SRC, REF, 3, 10)
        .await
        .expect("a cursor at the floor resumes");
    assert!(at_floor.events.is_empty());
    assert_eq!(at_floor.earliest_available, 4);
    let continued = store
        .append_hosted_journal_events(RETAINED_SRC, REF, &[upsert("HDB-R4", "r-four")])
        .await
        .expect("append after retained purge");
    assert_eq!(
        continued,
        vec![4],
        "the retained scope counter also survives"
    );

    // Phase 6: guards refuse without moving anything, and an
    // empty scope compacts to a seq-0 cut.
    let beyond_head = store
        .prepare_hosted_journal_checkpoint(SRC, REF, Some(999))
        .await
        .expect_err("checkpoint beyond the head");
    assert!(matches!(beyond_head, OpStoreError::InvalidInput(_)));
    let below_floor = store
        .prepare_hosted_journal_checkpoint(SRC, REF, Some(3))
        .await
        .expect_err("checkpoint below the published floor");
    assert!(matches!(
        below_floor,
        OpStoreError::InvalidInput("journalCheckpointFloor")
    ));
    let unknown_publish = store
        .publish_hosted_journal_checkpoint(SRC, REF, 999)
        .await
        .expect_err("publish without prepare");
    assert!(matches!(
        unknown_publish,
        OpStoreError::InvalidInput("journalCheckpoint")
    ));

    let empty_report = store
        .compact_hosted_journal(EMPTY_SRC, REF, None)
        .await
        .expect("compact empty scope");
    assert_eq!(empty_report.checkpoint_sequence, 0);
    assert_eq!(empty_report.purged_events, 0);
    assert_eq!(empty_report.earliest_available, 1);
    assert_eq!(empty_report.head, 0);
    let empty_cut = store
        .published_hosted_journal_checkpoint(EMPTY_SRC, REF)
        .await
        .expect("published empty cut")
        .expect("seq-0 cut is published");
    assert!(empty_cut.items.is_empty());
    let empty_first = store
        .append_hosted_journal_events(EMPTY_SRC, REF, &[upsert("HDB-E1", "e-one")])
        .await
        .expect("append to formerly empty scope");
    assert_eq!(empty_first, vec![1]);

    // Phase 7 (floor regression): a published floor whose
    // items were tampered with must stop prepare and publish
    // before any fold, leaving the cut, the candidate and
    // every retained event untouched. The floor here is the
    // seq-9 cut published in Phase 4; its stored hash is
    // never touched, only one item's content is rewritten.
    let eleventh = store
        .append_hosted_journal_events(SRC, REF, &[upsert("HDB-11", "eleven")])
        .await
        .expect("append floor-regression tail");
    assert_eq!(eleventh, vec![11]);
    let prepared11 = store
        .prepare_hosted_journal_checkpoint(SRC, REF, Some(11))
        .await
        .expect("prepare checkpoint 11 over the intact floor");
    assert_eq!(
        prepared11.item_count, 7,
        "floor items plus HDB-10 and HDB-11"
    );
    sqlx::query(
        "UPDATE hosted_journal_checkpoint_items SET content = 'tampered-floor' \
         WHERE source_key = $1 AND ref_name = $2 AND checkpoint_sequence = 9 AND item_id = 'HDB-9'",
    )
    .bind(SRC)
    .bind(REF)
    .execute(&pool)
    .await
    .expect("tamper the published floor item");
    let refused_prepare = store
        .prepare_hosted_journal_checkpoint(SRC, REF, Some(11))
        .await
        .expect_err("tampered floor must refuse to prepare");
    assert!(
        matches!(
            refused_prepare,
            OpStoreError::JournalCheckpointVerificationFailed { sequence: 9, .. }
        ),
        "floor refusal names the floor cut, got {refused_prepare:?}"
    );
    let refused_publish = store
        .publish_hosted_journal_checkpoint(SRC, REF, 11)
        .await
        .expect_err("tampered floor must refuse to publish");
    assert!(
        matches!(
            refused_publish,
            OpStoreError::JournalCheckpointVerificationFailed { sequence: 9, .. }
        ),
        "publish refusal names the floor cut, got {refused_publish:?}"
    );
    let refused_read = store
        .published_hosted_journal_checkpoint(SRC, REF)
        .await
        .expect_err("tampered floor must refuse to be handed out");
    assert!(
        matches!(
            refused_read,
            OpStoreError::JournalCheckpointVerificationFailed { sequence: 9, .. }
        ),
        "read refusal names the floor cut, got {refused_read:?}"
    );
    // Nothing moved while the floor was tampered: the seq-9
    // floor is still the published cut, the seq-11 candidate
    // is still unpublished with its prepared items intact,
    // and both retained deltas survive. Checked by SQL
    // because the verified reader above now (correctly)
    // refuses to hand the tampered floor out.
    let floor_row: (i64, bool) = sqlx::query_as(
        "SELECT sequence, published FROM hosted_journal_checkpoints \
         WHERE source_key = $1 AND ref_name = $2 AND published",
    )
    .bind(SRC)
    .bind(REF)
    .fetch_one(&pool)
    .await
    .expect("published floor row after refusals");
    assert_eq!(floor_row, (9, true), "the floor cut did not move");
    let candidate_published: bool = sqlx::query_scalar(
        "SELECT published FROM hosted_journal_checkpoints \
         WHERE source_key = $1 AND ref_name = $2 AND sequence = 11",
    )
    .bind(SRC)
    .bind(REF)
    .fetch_one(&pool)
    .await
    .expect("candidate row after refusals");
    assert!(!candidate_published, "the candidate stayed unpublished");
    let candidate_items: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM hosted_journal_checkpoint_items \
         WHERE source_key = $1 AND ref_name = $2 AND checkpoint_sequence = 11",
    )
    .bind(SRC)
    .bind(REF)
    .fetch_one(&pool)
    .await
    .expect("candidate items after refusals");
    assert_eq!(
        candidate_items, 7,
        "candidate items were not rewritten by the refusals"
    );
    let (floor_kept, floor_earliest) = drain_after(&store, SRC, 0).await;
    assert_eq!(floor_earliest, 10, "no purge happened");
    assert_eq!(
        floor_kept.iter().map(|row| row.0).collect::<Vec<_>>(),
        vec![10, 11],
        "every retained delta survived the refusals"
    );
    // Repairing the floor item lets the very same publish
    // succeed, proving the refusals applied nothing.
    sqlx::query(
        "UPDATE hosted_journal_checkpoint_items SET content = 'nine' \
         WHERE source_key = $1 AND ref_name = $2 AND checkpoint_sequence = 9 AND item_id = 'HDB-9'",
    )
    .bind(SRC)
    .bind(REF)
    .execute(&pool)
    .await
    .expect("restore floor item");
    let report11 = store
        .publish_hosted_journal_checkpoint(SRC, REF, 11)
        .await
        .expect("publish checkpoint 11 after floor repair");
    assert_eq!(report11.purged_events, 2);
    assert_eq!(report11.earliest_available, 12);
    assert_eq!(report11.head, 11);
}
