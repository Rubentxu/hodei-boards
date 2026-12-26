//! Sync staging journeys (HDB-73 / DIST-SYN1): the cursor advances
//! only after events persist, replays insert nothing, conflicting
//! payloads fail whole, and purging one account+source leaves other
//! accounts untouched.

use hodei_boards_core::{RemoteEvent, SourceRevision, SyncCursorKey};
use hodei_boards_store::journal::OpStoreError;
use hodei_boards_store::sqlite::SqliteOperationStore;
use hodei_boards_store::SyncStore;
use hodei_hrn::Hrn;

fn key(account: &str, source: &str, ref_name: &str) -> SyncCursorKey {
    let hrn = Hrn::new(
        "hodei",
        "boards",
        "global",
        account,
        "BacklogSource",
        source,
    )
    .expect("source hrn");
    SyncCursorKey::new(account, hrn, ref_name).expect("sync key")
}

fn rev(n: u64) -> SourceRevision {
    SourceRevision::git_sha(format!("{n:064x}"), "HEAD").expect("revision")
}

#[tokio::test]
async fn cursor_advances_after_persist_and_replays_insert_nothing() {
    let store = SqliteOperationStore::in_memory().expect("store");
    let key = key("acme", "src-a", "refs/heads/main");
    let events = vec![
        RemoteEvent::upsert(1, "HDB-1", "doc-v1").expect("e1"),
        RemoteEvent::tombstone(2, "HDB-2").expect("e2"),
    ];
    let outcome = store
        .persist_fetch(&key, &events, &rev(1), None, 1_000, true, false)
        .await
        .expect("persist first");
    assert_eq!(outcome.inserted, 2);
    assert_eq!(outcome.duplicates, 0);
    assert_eq!(outcome.cursor.sequence(), 2);
    assert_eq!(outcome.cursor.revision(), Some(&rev(1)));

    // Replay of the identical page: nothing new, cursor unmoved.
    let replay = store
        .persist_fetch(&key, &events, &rev(1), None, 1_001, true, false)
        .await
        .expect("persist replay");
    assert_eq!(replay.inserted, 0);
    assert_eq!(replay.duplicates, 2);
    assert_eq!(replay.cursor.sequence(), 2);

    let staged = store.staged_events(&key).await.expect("staged");
    assert_eq!(staged, events);
    let (upserts, tombstones) = store.staged_counts(&key).await.expect("counts");
    assert_eq!((upserts, tombstones), (1, 1));
}

#[tokio::test]
async fn conflicting_payload_fails_whole_without_moving_cursor() {
    let store = SqliteOperationStore::in_memory().expect("store");
    let key = key("acme", "src-a", "refs/heads/main");
    store
        .persist_fetch(
            &key,
            &[RemoteEvent::upsert(2, "HDB-2", "doc-original").expect("e2")],
            &rev(2),
            None,
            1_000,
            true,
            false,
        )
        .await
        .expect("persist original");

    // Seq1 inserts first inside the transaction, then seq2 conflicts:
    // the whole transaction must roll back, cursor unmoved.
    let conflict = store
        .persist_fetch(
            &key,
            &[
                RemoteEvent::upsert(1, "HDB-1", "doc-new").expect("e1"),
                RemoteEvent::upsert(2, "HDB-2", "doc-rewritten").expect("e2b"),
            ],
            &rev(3),
            None,
            1_001,
            true,
            false,
        )
        .await;
    assert!(
        matches!(conflict, Err(OpStoreError::PayloadMismatch { .. })),
        "expected payload mismatch, got {conflict:?}"
    );
    let cursor = store
        .load_cursor(&key)
        .await
        .expect("cursor")
        .expect("cursor");
    assert_eq!(cursor.sequence(), 2);
    assert_eq!(cursor.revision(), Some(&rev(2)));
    let staged = store.staged_events(&key).await.expect("staged");
    assert_eq!(staged.len(), 1);
    assert_eq!(staged[0].sequence(), 2);
    assert_eq!(staged[0].kind().content(), Some("doc-original"));
}

#[tokio::test]
async fn purge_removes_only_the_named_account_and_source() {
    let store = SqliteOperationStore::in_memory().expect("store");
    let acme = key("acme", "src-a", "refs/heads/main");
    let other = key("other", "src-a", "refs/heads/main");
    for (cursor_key, content) in [(&acme, "acme-doc"), (&other, "other-doc")] {
        store
            .persist_fetch(
                cursor_key,
                &[RemoteEvent::upsert(1, "HDB-1", content).expect("e1")],
                &rev(1),
                None,
                1_000,
                true,
                false,
            )
            .await
            .expect("persist");
    }
    store
        .purge_source("acme", &acme.source_key())
        .await
        .expect("purge acme");
    assert!(store
        .load_cursor(&acme)
        .await
        .expect("acme cursor")
        .is_none());
    assert!(store
        .staged_events(&acme)
        .await
        .expect("acme staged")
        .is_empty());
    let survivor = store
        .load_cursor(&other)
        .await
        .expect("other cursor")
        .expect("other cursor survives");
    assert_eq!(survivor.sequence(), 1);
    assert_eq!(
        store
            .staged_events(&other)
            .await
            .expect("other staged")
            .len(),
        1
    );
}

#[tokio::test]
async fn rebuild_replaces_staged_replica_and_clears_gap_flag() {
    let store = SqliteOperationStore::in_memory().expect("store");
    let key = key("acme", "src-a", "refs/heads/main");
    store
        .persist_fetch(
            &key,
            &[RemoteEvent::upsert(1, "HDB-1", "stale-doc").expect("e1")],
            &rev(1),
            None,
            1_000,
            true,
            true,
        )
        .await
        .expect("persist with gap flag");
    let rebuilt = store
        .rebuild_staged(
            &key,
            &[
                RemoteEvent::upsert(10, "HDB-9", "fresh-doc").expect("e10"),
                RemoteEvent::tombstone(11, "HDB-1").expect("e11"),
            ],
            &rev(9),
            None,
            2_000,
            true,
        )
        .await
        .expect("rebuild");
    assert_eq!(rebuilt.sequence(), 11);
    assert!(!rebuilt.needs_rebuild());
    let staged = store.staged_events(&key).await.expect("staged");
    assert_eq!(staged.len(), 2);
    assert_eq!(staged[0].sequence(), 10);
    assert!(staged[1].kind().is_tombstone());
}

#[tokio::test]
async fn prefix_replay_never_moves_cursor_backwards() {
    let store = SqliteOperationStore::in_memory().expect("store");
    let key = key("acme", "src-a", "refs/heads/main");
    let advanced = vec![
        RemoteEvent::upsert(1, "HDB-1", "doc-1").expect("e1"),
        RemoteEvent::upsert(2, "HDB-2", "doc-2").expect("e2"),
        RemoteEvent::tombstone(3, "HDB-1").expect("e3"),
    ];
    store
        .persist_fetch(&key, &advanced, &rev(3), None, 1_000, true, false)
        .await
        .expect("persist advanced page");
    assert_eq!(
        store
            .load_cursor(&key)
            .await
            .expect("cursor")
            .expect("cursor")
            .sequence(),
        3
    );

    // Reviewer probe: replaying only seq1 must not rewind cursor 3→1.
    let prefix = store
        .persist_fetch(
            &key,
            &[RemoteEvent::upsert(1, "HDB-1", "doc-1").expect("e1 replay")],
            &rev(1),
            None,
            1_001,
            true,
            false,
        )
        .await
        .expect("persist prefix replay");
    assert_eq!(prefix.inserted, 0);
    assert_eq!(prefix.duplicates, 1);
    assert_eq!(prefix.cursor.sequence(), 3);
    assert_eq!(
        store
            .load_cursor(&key)
            .await
            .expect("cursor")
            .expect("cursor")
            .sequence(),
        3
    );

    // An older partial page arriving after an advanced one likewise
    // leaves the cursor untouched, and staging keeps all 3 events.
    let older = store
        .persist_fetch(
            &key,
            &[
                RemoteEvent::upsert(1, "HDB-1", "doc-1").expect("e1 again"),
                RemoteEvent::upsert(2, "HDB-2", "doc-2").expect("e2 again"),
            ],
            &rev(2),
            None,
            1_002,
            true,
            false,
        )
        .await
        .expect("persist older partial page");
    assert_eq!(older.inserted, 0);
    assert_eq!(older.cursor.sequence(), 3);
    assert_eq!(store.staged_events(&key).await.expect("staged").len(), 3);

    // Forward progress still works after the replays.
    let forward = store
        .persist_fetch(
            &key,
            &[RemoteEvent::upsert(4, "HDB-4", "doc-4").expect("e4")],
            &rev(4),
            None,
            1_003,
            true,
            false,
        )
        .await
        .expect("persist forward page");
    assert_eq!(forward.inserted, 1);
    assert_eq!(forward.cursor.sequence(), 4);
}
