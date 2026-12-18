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

#[tokio::test]
async fn postgres_passes_contract_suite() {
    let url = std::env::var("HDB22_TEST_DATABASE_URL")
        .expect("HDB22_TEST_DATABASE_URL must point at a real empty PostgreSQL database");
    let pool = sqlx::PgPool::connect(&url)
        .await
        .expect("connect test pool");
    // The suite assumes an empty store; drop any leftovers from a
    // previous aborted run against the same database.
    for table in [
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
    let version: String = sqlx::query_scalar("SHOW server_version")
        .fetch_one(&pool)
        .await
        .expect("server version");
    assert!(!version.is_empty(), "real PostgreSQL expected");
    let store = PgOperationStore::from_pool(pool).await.expect("pg store");
    common::run_contract_suite(Arc::new(store) as Arc<dyn OperationStore>).await;
}
