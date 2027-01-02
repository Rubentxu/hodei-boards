//! Local SQLite profile contract tests.

mod common;

use std::sync::Arc;

use hodei_boards_store::{OpStoreError, OperationStore, SqliteOperationStore};

#[tokio::test]
async fn sqlite_in_memory_passes_contract_suite() {
    let store = SqliteOperationStore::in_memory().expect("in-memory store");
    common::run_contract_suite(Arc::new(store)).await;
}

#[tokio::test]
async fn sqlite_in_memory_passes_lease_release_suite() {
    let store = SqliteOperationStore::in_memory().expect("in-memory store");
    common::run_lease_release_suite(Arc::new(store)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_concurrent_prepare_replays_one_record() {
    let store: Arc<dyn OperationStore> =
        Arc::new(SqliteOperationStore::in_memory().expect("in-memory store"));
    common::run_concurrent_prepare_suite(store.clone(), store).await;
}

#[test]
fn local_state_path_inside_canonical_tree_is_rejected() {
    let inside = std::env::temp_dir()
        .join("hdb22-check")
        .join("backlog")
        .join("state")
        .join("ops.db");
    let err = SqliteOperationStore::open_local(&inside)
        .expect_err("path inside backlog/ must be rejected");
    assert!(
        matches!(err, OpStoreError::InsideCanonicalTree(_)),
        "unexpected: {err:?}"
    );
}

#[tokio::test]
async fn local_file_store_survives_reopen() {
    let dir = std::env::temp_dir().join(format!("hdb22-reopen-{}", std::process::id()));
    let db_path = dir.join("operational-state").join("ops.db");
    let src = common::source("home-repo-hdb");
    {
        let store = SqliteOperationStore::open_local(&db_path).expect("open local store");
        store
            .acquire_writer(&src, common::REF, "writer-a", None, 0)
            .await
            .expect("acquire");
        store
            .prepare_and_enqueue_audit(
                common::prepare(
                    "op-persist",
                    &src,
                    b"persist-me",
                    "writer-a",
                    1,
                    None,
                    hodei_boards_store::SourceProfile::ExternalRemote,
                ),
                None,
            )
            .await
            .expect("prepare");
        store
            .confirm_and_enqueue_audit(
                common::confirm("op-persist", "writer-a", 1, "c-persist", "r-persist", None),
                None,
            )
            .await
            .expect("confirm");
    }
    let reopened = SqliteOperationStore::open_local(&db_path).expect("reopen local store");
    let receipt = reopened
        .receipt("op-persist")
        .await
        .expect("receipt after reopen");
    assert_eq!(receipt.state, hodei_boards_store::OperationState::Confirmed);
    assert_eq!(receipt.confirmed_commit.as_deref(), Some("c-persist"));
    let lease = reopened
        .current_writer(&src, common::REF)
        .await
        .expect("lease")
        .expect("lease exists");
    assert_eq!(lease.generation, 1);
    std::fs::remove_dir_all(&dir).ok();
}
