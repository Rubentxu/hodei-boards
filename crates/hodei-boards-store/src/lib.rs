//! Durable operational state for Hodei Boards.
//!
//! This crate owns the operational journal, receipts, writer
//! coordination, projections and audit outbox derived from or alongside
//! the canonical Git-native source. Git/Markdown remains the authority
//! for tasks and documents; nothing here confirms a canonical mutation
//! by itself, and no cross-system (Git/SQL) atomicity is claimed.
//!
//! Two profiles implement the same [`journal::OperationStore`] contract:
//! the local Hodei profile ([`sqlite`], SQLite file outside the
//! canonical tree) and, behind the `hosted-postgres` feature, the
//! hosted profile ([`postgres`], PostgreSQL).

#![forbid(unsafe_code)]

pub mod alias;
/// Optional background sync daemon core (HDB-84 / DIST-DAE1): socket
/// location, burst coalescing, cursor recovery planning and metrics.
/// The daemon is an accelerator over the journal and sync staging,
/// never an authority.
pub mod daemon;
pub mod journal;
pub mod local_project;
#[cfg(feature = "hosted-postgres")]
pub mod postgres;
pub mod registry;
pub mod sqlite;
pub mod sync;

pub use daemon::{
    daemon_socket_path, ensure_private_runtime_dir, missed_after, plan_recovery,
    resolve_runtime_dir, run_project_batches, BurstCoalescer, CoalescedBatch, DaemonError,
    DaemonMetrics, ProjectBatch, ProjectRunOutcome, RecoveryAction,
};
pub use journal::{
    canonical_source_key, payload_hash, push_queued, ActorProvenance, AuditOutboxEvent,
    AuditOutboxRecord, ConfirmOperation, ObservedOutcome, OpStoreError, OperationRecord,
    OperationState, OperationStore, OperationalReceipt, OperationalReceiptInput, PrepareOperation,
    ProjectionEntry, ProjectionHead, PushAuthority, PushPort, QueuedOperation, RebuildProjection,
    Receipt, SourceProfile, SubmitOutcome, WriterLease,
};
pub use local_project::{
    ChecklistEntry, ExportReport, ImportReport, LocalProject, LocalProjectError,
    LocalProjectParams, NewTask, ProjectAuthority, TaskEdit, TaskSnapshot, TaskSummary,
};
#[cfg(feature = "hosted-postgres")]
pub use postgres::PgOperationStore;
pub use sqlite::SqliteOperationStore;
pub use sync::{PersistFetchOutcome, SyncStore};

pub use alias::{AliasStore, AliasStoreError};
