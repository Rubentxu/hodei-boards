//! Hosted PostgreSQL profile for the operation store.
//!
//! Implements the same [`crate::journal::OperationStore`] contract as
//! the local SQLite profile, persisting journal, coordination,
//! operational requests/receipts and the audit outbox in PostgreSQL
//! transactions. Enabled by the `hosted-postgres` feature.
