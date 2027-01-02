//! Hosted PostgreSQL profile contract test (feature `hosted-postgres`).
//!
//! Requires `HDB22_TEST_DATABASE_URL` pointing at an empty database on
//! a real PostgreSQL instance (the evidence runner provisions a
//! temporary one under /tmp). Without the variable the test fails
//! loudly instead of passing vacuously.

#![cfg(feature = "hosted-postgres")]

mod common;

use std::sync::Arc;

use hodei_boards_store::{OperationStore, PgOperationStore};

fn test_database_url() -> String {
    std::env::var("HDB22_TEST_DATABASE_URL")
        .expect("HDB22_TEST_DATABASE_URL must point at a real empty PostgreSQL database")
}

async fn fresh_pool(url: &str) -> sqlx::PgPool {
    let pool = sqlx::PgPool::connect(url).await.expect("connect test pool");
    // The suites assume an empty store; drop any leftovers from a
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
    pool
}

// One test drives both phases sequentially against the shared test
// database: parallel test binaries would drop each other's tables.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_passes_contract_suite() {
    let url = test_database_url();
    let pool = fresh_pool(&url).await;
    let version: String = sqlx::query_scalar("SHOW server_version")
        .fetch_one(&pool)
        .await
        .expect("server version");
    assert!(!version.is_empty(), "real PostgreSQL expected");
    let store_a: Arc<dyn OperationStore> =
        Arc::new(PgOperationStore::from_pool(pool).await.expect("pg store A"));
    common::run_contract_suite(store_a.clone()).await;
    // Concurrent identical prepares arrive through a second pool, so
    // they run on independent connections against the same database.
    let pool_b = sqlx::PgPool::connect(&url)
        .await
        .expect("connect second test pool");
    let store_b: Arc<dyn OperationStore> = Arc::new(
        PgOperationStore::from_pool(pool_b)
            .await
            .expect("pg store B"),
    );
    common::run_concurrent_prepare_suite(store_a.clone(), store_b).await;
    common::run_lease_release_suite(store_a).await;
}
