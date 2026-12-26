//! Durable provisional-to-final alias map (HDB-76 / DIST-SYN4).
//!
//! Two disconnected clones mint the same provisional human number for
//! different tasks. Their stable identities differ because each is
//! composed from the creating journal operation identity (DIST-SYN2),
//! so publication to one authority assigns unique final aliases and
//! both tasks survive. Assignments are persisted one per transaction
//! keyed by stable identity: interrupting a publication leaves the
//! already-assigned prefix durable, and repeating the delivery
//! replays those finals and continues, yielding the same map. A
//! pre-existing task is recorded once at its historical alias and can
//! never be renumbered.
//!
//! The SQLite profile implements [`AliasStore`]. The hosted
//! PostgreSQL profile does not implement the alias map yet; that gap
//! is explicit, mirroring the sync-staging gap in [`crate::sync`].

use std::fmt;

use async_trait::async_trait;
use hodei_boards_core::{
    AliasAssignment, AliasError, AliasState, HumanAlias, PendingAssignment, StableWorkItemId,
};
use rusqlite::{params, OptionalExtension, TransactionBehavior};

use crate::journal::{canonical_source_key, OpStoreError};
use crate::sqlite::{poisoned, SqliteOperationStore};

fn backend(error: impl fmt::Display) -> AliasStoreError {
    AliasStoreError::Backend(error.to_string())
}

/// Failure of an alias-store call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AliasStoreError {
    /// The pure core alias contract rejected the request.
    Core(AliasError),
    /// Input does not satisfy the alias-store contract.
    InvalidInput(&'static str),
    /// The SQL backend failed.
    Backend(String),
}

impl fmt::Display for AliasStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Core(error) => write!(f, "{error}"),
            Self::InvalidInput(field) => write!(f, "invalid {field}"),
            Self::Backend(message) => write!(f, "alias store backend failed: {message}"),
        }
    }
}

impl std::error::Error for AliasStoreError {}

impl From<AliasError> for AliasStoreError {
    fn from(error: AliasError) -> Self {
        Self::Core(error)
    }
}

impl From<OpStoreError> for AliasStoreError {
    fn from(error: OpStoreError) -> Self {
        match error {
            OpStoreError::InvalidInput(field) => Self::InvalidInput(field),
            other => Self::Backend(other.to_string()),
        }
    }
}

fn decode_assignment(
    stable: String,
    provisional: String,
    final_alias: String,
    parent_stable: Option<String>,
    pre_existing: i64,
) -> Result<AliasAssignment, AliasStoreError> {
    let stable = StableWorkItemId::from_operation_key(&stable)
        .map_err(|_| backend("bad alias row: stable identity"))?;
    let provisional =
        HumanAlias::parse(&provisional).map_err(|_| backend("bad alias row: provisional alias"))?;
    let final_alias =
        HumanAlias::parse(&final_alias).map_err(|_| backend("bad alias row: final alias"))?;
    let parent_stable = parent_stable
        .map(|value| {
            StableWorkItemId::from_operation_key(&value)
                .map_err(|_| backend("bad alias row: parent identity"))
        })
        .transpose()?;
    if pre_existing != 0 {
        if provisional != final_alias || parent_stable.is_some() {
            return Err(backend("bad alias row: pre-existing shape"));
        }
        return Ok(AliasAssignment::pre_existing(stable, final_alias));
    }
    Ok(AliasAssignment::new(
        stable,
        provisional,
        final_alias,
        parent_stable,
    ))
}

fn load_state_on(
    conn: &rusqlite::Connection,
    source_key: &str,
) -> Result<AliasState, AliasStoreError> {
    let mut stmt = conn
        .prepare(
            "SELECT stable_id, provisional_alias, final_alias, parent_stable_id, \
             pre_existing FROM alias_assignments WHERE source_key = ?1 ORDER BY final_alias",
        )
        .map_err(backend)?;
    let rows = stmt
        .query_map(params![source_key], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })
        .map_err(backend)?;
    let mut assignments = Vec::new();
    for row in rows {
        let (stable, provisional, final_alias, parent_stable, pre_existing) =
            row.map_err(backend)?;
        assignments.push(decode_assignment(
            stable,
            provisional,
            final_alias,
            parent_stable,
            pre_existing,
        )?);
    }
    Ok(AliasState::from_assignments(assignments)?)
}

fn insert_assignment_on(
    tx: &rusqlite::Transaction<'_>,
    source_key: &str,
    assignment: &AliasAssignment,
) -> Result<(), AliasStoreError> {
    tx.execute(
        "INSERT INTO alias_assignments (source_key, stable_id, provisional_alias, \
         final_alias, parent_stable_id, pre_existing) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            source_key,
            assignment.stable().as_str(),
            assignment.provisional().as_str(),
            assignment.final_alias().as_str(),
            assignment.parent_stable().map(StableWorkItemId::as_str),
            i64::from(assignment.is_pre_existing()),
        ],
    )
    .map_err(backend)?;
    Ok(())
}

/// Persistence port for the provisional-to-final alias map.
///
/// Each write is one immediate transaction in the backing store: the
/// state is loaded, the pure core allocator decides, and a new
/// assignment is inserted before commit. Repeating a delivery
/// consults the stored rows first, so a repeated or resumed publish
/// returns the same finals and mints nothing new.
#[async_trait]
pub trait AliasStore: Send + Sync {
    /// Freezes one pre-existing task at its historical alias.
    /// Replaying the same stable identity and alias returns the
    /// stored assignment; a different alias for the same stable
    /// identity is rejected and the historical number never moves.
    async fn record_pre_existing(
        &self,
        source_key: &str,
        stable: &StableWorkItemId,
        alias: &HumanAlias,
    ) -> Result<AliasAssignment, AliasStoreError>;

    /// Assigns (or replays) the final alias of one pending task.
    /// Parents must be assigned before their subtasks.
    async fn assign(
        &self,
        source_key: &str,
        pending: &PendingAssignment,
    ) -> Result<AliasAssignment, AliasStoreError>;

    /// Publishes a batch in order, one durable transaction per task.
    /// Interruption leaves the assigned prefix durable; repeating the
    /// same batch replays it and completes the rest with the same map.
    async fn publish_batch(
        &self,
        source_key: &str,
        pending: &[PendingAssignment],
    ) -> Result<Vec<AliasAssignment>, AliasStoreError>;

    /// Returns the stored assignment of one stable identity.
    async fn assignment_for(
        &self,
        source_key: &str,
        stable: &StableWorkItemId,
    ) -> Result<Option<AliasAssignment>, AliasStoreError>;

    /// Lists every stored assignment of a source, ordered by final alias.
    async fn assignments(&self, source_key: &str) -> Result<Vec<AliasAssignment>, AliasStoreError>;
}

#[async_trait]
impl AliasStore for SqliteOperationStore {
    async fn record_pre_existing(
        &self,
        source_key: &str,
        stable: &StableWorkItemId,
        alias: &HumanAlias,
    ) -> Result<AliasAssignment, AliasStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        let mut state = load_state_on(&tx, &source_key)?;
        let existed = state.assignment_for(stable).is_some();
        let assignment = state.record_pre_existing(stable.clone(), alias.clone())?;
        if !existed {
            insert_assignment_on(&tx, &source_key, &assignment)?;
        }
        tx.commit().map_err(backend)?;
        Ok(assignment)
    }

    async fn assign(
        &self,
        source_key: &str,
        pending: &PendingAssignment,
    ) -> Result<AliasAssignment, AliasStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        let mut state = load_state_on(&tx, &source_key)?;
        let existed = state.assignment_for(pending.stable()).is_some();
        let assignment = state.assign(pending)?;
        if !existed {
            insert_assignment_on(&tx, &source_key, &assignment)?;
        }
        tx.commit().map_err(backend)?;
        Ok(assignment)
    }

    async fn publish_batch(
        &self,
        source_key: &str,
        pending: &[PendingAssignment],
    ) -> Result<Vec<AliasAssignment>, AliasStoreError> {
        let mut out = Vec::with_capacity(pending.len());
        for item in pending {
            out.push(self.assign(source_key, item).await?);
        }
        Ok(out)
    }

    async fn assignment_for(
        &self,
        source_key: &str,
        stable: &StableWorkItemId,
    ) -> Result<Option<AliasAssignment>, AliasStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        let row = conn
            .query_row(
                "SELECT stable_id, provisional_alias, final_alias, parent_stable_id, \
                 pre_existing FROM alias_assignments \
                 WHERE source_key = ?1 AND stable_id = ?2",
                params![source_key, stable.as_str()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, i64>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(backend)?;
        match row {
            Some((stable_id, provisional, final_alias, parent, pre_existing)) => Ok(Some(
                decode_assignment(stable_id, provisional, final_alias, parent, pre_existing)?,
            )),
            None => Ok(None),
        }
    }

    async fn assignments(&self, source_key: &str) -> Result<Vec<AliasAssignment>, AliasStoreError> {
        let source_key = canonical_source_key(source_key)?;
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        Ok(load_state_on(&conn, &source_key)?.assignments().to_vec())
    }
}
