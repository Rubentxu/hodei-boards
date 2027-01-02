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
//! hosted profile (`postgres`, PostgreSQL).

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
/// Reversible rehearsal of a pinned import plan over a trial
/// destination (HDB-97 / DIST-MIG2): journaled, interruptible and
/// resumable apply, comparison against the plan, and a revert that
/// preserves later writes. A trial parcours over the journal, never
/// a production authority change.
pub mod rehearsal;
pub mod sqlite;
pub mod sync;

pub use daemon::{
    daemon_socket_path, ensure_private_runtime_dir, missed_after, plan_recovery,
    resolve_runtime_dir, run_project_batches, BurstCoalescer, CoalescedBatch, DaemonError,
    DaemonMetrics, PageProvider, PageProviderError, ProjectBatch, ProjectRunOutcome,
    RecoveryAction,
};
pub use journal::{
    canonical_source_key, payload_hash, push_queued, ActorProvenance, AuditOutboxEvent,
    AuditOutboxRecord, ConfirmOperation, ObservedOutcome, OpStoreError, OperationRecord,
    OperationState, OperationStore, OperationalReceipt, OperationalReceiptInput, PrepareOperation,
    ProjectionEntry, ProjectionHead, PushAuthority, PushPort, QueuedOperation, RebuildProjection,
    Receipt, SourceProfile, SubmitOutcome, WriterLease, PENDING_AUDIT_PAGE_SIZE,
};
pub use local_project::{
    ChecklistEntry, ExportReport, ImportReport, LocalProject, LocalProjectError,
    LocalProjectParams, NewTask, ProjectAuthority, TaskEdit, TaskSnapshot, TaskSummary,
};
#[cfg(feature = "hosted-postgres")]
pub use postgres::{
    CommonCut, HostedJournalCheckpoint, HostedJournalCheckpointInfo, HostedJournalCheckpointItem,
    HostedJournalCompactionReport, HostedJournalEventInput, HostedJournalEventKind,
    HostedJournalPage, PgOperationStore, Readiness, CURRENT_SCHEMA_VERSION,
    MAX_HOSTED_JOURNAL_PAGE_SIZE, MIGRATION_ADVISORY_LOCK_KEY,
};
pub use rehearsal::{
    apply_rehearsal, compare_rehearsal, rehearsal_apply_key, rehearsal_apply_ref,
    rehearsal_authority, rehearsal_revert_key, rehearsal_revert_ref, revert_rehearsal, ApplyEntry,
    ApplyEntryStatus, ApplyOptions, ApplyReport, ComparisonEntry, ComparisonStatus,
    RehearsalComparison, RehearsalElement, RehearsalError, RehearsalMarker, RehearsalPlan,
    RevertEntry, RevertOutcome, RevertReport, REHEARSAL_MARKER_FILE, REHEARSAL_SCHEMA_VERSION,
};
pub use sqlite::SqliteOperationStore;
pub use sync::{PersistFetchOutcome, SyncStore};

pub use alias::{AliasStore, AliasStoreError};
