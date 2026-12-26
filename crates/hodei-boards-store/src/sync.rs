//! Durable incremental sync staging (HDB-73 / DIST-SYN1).
//!
//! Fetch downloads remote events into a staged replica keyed by
//! (account, source, ref) and advances the cursor only inside the
//! same transaction that persisted the events: a failed insert leaves
//! the cursor unmoved, and a replayed page inserts nothing twice.
//! Staging is not integration: this module never writes operations,
//! confirmed heads, projections or task documents, so a background
//! fetch cannot change the revision an earlier edit expects.
//!
//! The SQLite profile implements [`SyncStore`] over the same database
//! file as the operation journal. The hosted PostgreSQL profile does
//! not implement sync staging yet; that gap is explicit, not hidden
//! behind a stub.

use async_trait::async_trait;
use hodei_boards_core::{
    RemoteEvent, RemoteEventKind, RevisionKind, SourceRevision, SyncCursor, SyncCursorKey,
};
use rusqlite::{params, OptionalExtension, Transaction, TransactionBehavior};

use crate::journal::{canonical_source_key, OpStoreError};
use crate::sqlite::{backend, poisoned, SqliteOperationStore};

/// Outcome of persisting one fetched page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistFetchOutcome {
    /// Events newly inserted into the staged replica.
    pub inserted: usize,
    /// Events already staged with identical content (skipped).
    pub duplicates: usize,
    /// Cursor after the transaction committed.
    pub cursor: SyncCursor,
}

fn invalid(field: &'static str) -> OpStoreError {
    OpStoreError::InvalidInput(field)
}

fn check_account(account: &str) -> Result<(), OpStoreError> {
    if account.is_empty()
        || account.len() > 256
        || account.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(invalid("account"));
    }
    Ok(())
}

fn check_sequences(events: &[RemoteEvent]) -> Result<(), OpStoreError> {
    let mut previous: Option<u64> = None;
    for event in events {
        if previous.is_some_and(|prior| event.sequence() <= prior) {
            return Err(invalid("fetchSequences"));
        }
        previous = Some(event.sequence());
    }
    Ok(())
}

fn conflict_key(key: &SyncCursorKey, sequence: u64) -> String {
    format!(
        "sync:{}:{}:{}:{}",
        key.account(),
        key.source_key(),
        key.ref_name(),
        sequence
    )
}

fn encode_revision(
    revision: &SourceRevision,
) -> (&'static str, String, Option<String>, Option<String>) {
    (
        revision.kind().as_str(),
        revision.value().to_string(),
        revision.provider().map(str::to_string),
        revision.git_ref().map(str::to_string),
    )
}

fn decode_revision(
    kind: Option<String>,
    value: Option<String>,
    provider: Option<String>,
    git_ref: Option<String>,
) -> Result<Option<SourceRevision>, OpStoreError> {
    match (kind, value) {
        (Some(kind), Some(value)) => {
            let parsed =
                RevisionKind::parse(&kind).ok_or_else(|| backend("bad sync revision kind"))?;
            let revision =
                SourceRevision::from_parts(parsed, &value, provider.as_deref(), git_ref.as_deref())
                    .map_err(|_| backend("bad sync revision"))?;
            Ok(Some(revision))
        }
        (None, None) => Ok(None),
        _ => Err(backend("partial sync revision columns")),
    }
}

type CursorRow = (
    i64,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    i64,
    i64,
);

fn cursor_from_row(key: SyncCursorKey, row: CursorRow) -> Result<SyncCursor, OpStoreError> {
    let revision = decode_revision(row.1, row.2, row.3, row.4)?;
    Ok(SyncCursor::new(
        key,
        row.0.max(0) as u64,
        revision,
        row.5,
        row.6,
        row.7 != 0,
        row.8 != 0,
    ))
}

fn load_cursor_on(
    conn: &rusqlite::Connection,
    key: &SyncCursorKey,
) -> Result<Option<SyncCursor>, OpStoreError> {
    let row = conn
        .query_row(
            "SELECT sequence, revision_kind, revision_value, revision_provider, \
             revision_git_ref, content_digest, observed_at_unix, last_page_complete, \
             needs_rebuild FROM sync_cursors \
             WHERE account = ?1 AND source_key = ?2 AND ref_name = ?3",
            params![key.account(), key.source_key(), key.ref_name()],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, i64>(7)?,
                    row.get::<_, i64>(8)?,
                ))
            },
        )
        .optional()
        .map_err(backend)?;
    match row {
        Some(row) => Ok(Some(cursor_from_row(key.clone(), row)?)),
        None => Ok(None),
    }
}

fn upsert_cursor_on(
    tx: &Transaction<'_>,
    key: &SyncCursorKey,
    sequence: u64,
    revision: &SourceRevision,
    content_digest: Option<&str>,
    observed_at_unix: i64,
    complete: bool,
    needs_rebuild: bool,
) -> Result<(), OpStoreError> {
    let (kind, value, provider, git_ref) = encode_revision(revision);
    tx.execute(
        "INSERT INTO sync_cursors (account, source_key, ref_name, sequence, revision_kind, \
         revision_value, revision_provider, revision_git_ref, content_digest, observed_at_unix, \
         last_page_complete, needs_rebuild) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) \
         ON CONFLICT(account, source_key, ref_name) DO UPDATE SET \
         sequence = excluded.sequence, revision_kind = excluded.revision_kind, \
         revision_value = excluded.revision_value, revision_provider = excluded.revision_provider, \
         revision_git_ref = excluded.revision_git_ref, content_digest = excluded.content_digest, \
         observed_at_unix = excluded.observed_at_unix, \
         last_page_complete = excluded.last_page_complete, needs_rebuild = excluded.needs_rebuild",
        params![
            key.account(),
            key.source_key(),
            key.ref_name(),
            sequence as i64,
            kind,
            value,
            provider,
            git_ref,
            content_digest,
            observed_at_unix,
            i64::from(complete),
            i64::from(needs_rebuild),
        ],
    )
    .map_err(backend)?;
    Ok(())
}

/// Inserts one staged event. Returns `true` when newly inserted,
/// `false` when the same sequence already holds identical content.
/// A different payload under the same sequence aborts the caller's
/// transaction, so the cursor cannot advance past a conflict.
fn insert_event_on(
    tx: &Transaction<'_>,
    key: &SyncCursorKey,
    event: &RemoteEvent,
) -> Result<bool, OpStoreError> {
    let (kind, content) = match event.kind() {
        RemoteEventKind::Upsert { content } => ("upsert", Some(content.as_str())),
        RemoteEventKind::Tombstone => ("tombstone", None),
    };
    let existing = tx
        .query_row(
            "SELECT kind, content FROM sync_staged_events \
             WHERE account = ?1 AND source_key = ?2 AND ref_name = ?3 AND sequence = ?4",
            params![
                key.account(),
                key.source_key(),
                key.ref_name(),
                event.sequence() as i64,
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )
        .optional()
        .map_err(backend)?;
    if let Some((existing_kind, existing_content)) = existing {
        if existing_kind == kind && existing_content.as_deref() == content {
            return Ok(false);
        }
        return Err(OpStoreError::PayloadMismatch {
            key: conflict_key(key, event.sequence()),
        });
    }
    tx.execute(
        "INSERT INTO sync_staged_events (account, source_key, ref_name, sequence, item_id, kind, content) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            key.account(),
            key.source_key(),
            key.ref_name(),
            event.sequence() as i64,
            event.item_id(),
            kind,
            content,
        ],
    )
    .map_err(backend)?;
    Ok(true)
}

/// Persistence port for fetch staging and sync cursors.
///
/// Every write is one transaction in the backing store: staged events
/// and the cursor advance commit or roll back together, so the cursor
/// only ever points past events that were durably persisted.
#[async_trait]
pub trait SyncStore: Send + Sync {
    /// Loads the cursor for `key`, when a fetch was persisted before.
    async fn load_cursor(&self, key: &SyncCursorKey) -> Result<Option<SyncCursor>, OpStoreError>;

    /// Lists staged events for `key` in sequence order (tombstones
    /// included as explicit rows).
    async fn staged_events(&self, key: &SyncCursorKey) -> Result<Vec<RemoteEvent>, OpStoreError>;

    /// Counts staged upserts and tombstones for `key`.
    async fn staged_counts(&self, key: &SyncCursorKey) -> Result<(usize, usize), OpStoreError>;

    /// Records a remote observation without staged events (up-to-date
    /// or gap-empty pages). The sequence never moves here.
    #[allow(clippy::too_many_arguments)]
    async fn record_observation(
        &self,
        key: &SyncCursorKey,
        revision: &SourceRevision,
        content_digest: Option<&str>,
        observed_at_unix: i64,
        complete: bool,
        needs_rebuild: bool,
    ) -> Result<SyncCursor, OpStoreError>;

    /// Persists fetched events and advances the cursor to the last
    /// event in the same transaction. Identical replays insert
    /// nothing; a conflicting payload under a known sequence fails
    /// whole and leaves the cursor unmoved.
    #[allow(clippy::too_many_arguments)]
    async fn persist_fetch(
        &self,
        key: &SyncCursorKey,
        events: &[RemoteEvent],
        revision: &SourceRevision,
        content_digest: Option<&str>,
        observed_at_unix: i64,
        complete: bool,
        needs_rebuild: bool,
    ) -> Result<PersistFetchOutcome, OpStoreError>;

    /// Replaces the staged replica with a full authorized snapshot
    /// and repositions the cursor at its last event. Local work
    /// (operations, heads, documents) is never touched.
    async fn rebuild_staged(
        &self,
        key: &SyncCursorKey,
        events: &[RemoteEvent],
        revision: &SourceRevision,
        content_digest: Option<&str>,
        observed_at_unix: i64,
        complete: bool,
    ) -> Result<SyncCursor, OpStoreError>;

    /// Drops every cursor and staged event of one account+source
    /// (permission loss): inaccessible views must not survive.
    async fn purge_source(&self, account: &str, source_key: &str) -> Result<(), OpStoreError>;
}

#[async_trait]
impl SyncStore for SqliteOperationStore {
    async fn load_cursor(&self, key: &SyncCursorKey) -> Result<Option<SyncCursor>, OpStoreError> {
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        load_cursor_on(&conn, key)
    }

    async fn staged_events(&self, key: &SyncCursorKey) -> Result<Vec<RemoteEvent>, OpStoreError> {
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        let mut stmt = conn
            .prepare(
                "SELECT sequence, item_id, kind, content FROM sync_staged_events \
                 WHERE account = ?1 AND source_key = ?2 AND ref_name = ?3 ORDER BY sequence",
            )
            .map_err(backend)?;
        let rows = stmt
            .query_map(
                params![key.account(), key.source_key(), key.ref_name()],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .map_err(backend)?;
        let mut out = Vec::new();
        for row in rows {
            let (sequence, item_id, kind, content) = row.map_err(backend)?;
            let event = match (kind.as_str(), content) {
                ("upsert", Some(content)) => {
                    RemoteEvent::upsert(sequence.max(0) as u64, item_id, content)
                }
                ("tombstone", None) => RemoteEvent::tombstone(sequence.max(0) as u64, item_id),
                _ => return Err(backend("bad staged event row")),
            }
            .map_err(|_| backend("bad staged event row"))?;
            out.push(event);
        }
        Ok(out)
    }

    async fn staged_counts(&self, key: &SyncCursorKey) -> Result<(usize, usize), OpStoreError> {
        let conn = self.conn.lock().map_err(|_| poisoned())?;
        let mut stmt = conn
            .prepare(
                "SELECT kind, COUNT(*) FROM sync_staged_events \
                 WHERE account = ?1 AND source_key = ?2 AND ref_name = ?3 GROUP BY kind",
            )
            .map_err(backend)?;
        let rows = stmt
            .query_map(
                params![key.account(), key.source_key(), key.ref_name()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .map_err(backend)?;
        let (mut upserts, mut tombstones) = (0usize, 0usize);
        for row in rows {
            let (kind, count) = row.map_err(backend)?;
            match kind.as_str() {
                "upsert" => upserts = count.max(0) as usize,
                "tombstone" => tombstones = count.max(0) as usize,
                _ => return Err(backend("bad staged kind")),
            }
        }
        Ok((upserts, tombstones))
    }

    async fn record_observation(
        &self,
        key: &SyncCursorKey,
        revision: &SourceRevision,
        content_digest: Option<&str>,
        observed_at_unix: i64,
        complete: bool,
        needs_rebuild: bool,
    ) -> Result<SyncCursor, OpStoreError> {
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx: Transaction<'_> = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        let sequence = load_cursor_on(&tx, key)?.map_or(0, |cursor| cursor.sequence());
        upsert_cursor_on(
            &tx,
            key,
            sequence,
            revision,
            content_digest,
            observed_at_unix,
            complete,
            needs_rebuild,
        )?;
        tx.commit().map_err(backend)?;
        Ok(SyncCursor::new(
            key.clone(),
            sequence,
            Some(revision.clone()),
            content_digest.map(str::to_string),
            observed_at_unix,
            complete,
            needs_rebuild,
        ))
    }

    async fn persist_fetch(
        &self,
        key: &SyncCursorKey,
        events: &[RemoteEvent],
        revision: &SourceRevision,
        content_digest: Option<&str>,
        observed_at_unix: i64,
        complete: bool,
        needs_rebuild: bool,
    ) -> Result<PersistFetchOutcome, OpStoreError> {
        check_sequences(events)?;
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx: Transaction<'_> = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        let existing_sequence = load_cursor_on(&tx, key)?.map_or(0, |cursor| cursor.sequence());
        let (mut inserted, mut duplicates) = (0usize, 0usize);
        for event in events {
            if insert_event_on(&tx, key, event)? {
                inserted += 1;
            } else {
                duplicates += 1;
            }
        }
        // The cursor is monotone: it advances to the last persisted
        // event but never moves backwards, so replaying an old prefix
        // page after a newer one cannot rewind the resume position.
        let sequence = events.last().map_or(existing_sequence, |event| {
            existing_sequence.max(event.sequence())
        });
        // The cursor advances only here, after every insert above
        // succeeded inside this transaction; any error drops the
        // transaction without moving the stored cursor.
        upsert_cursor_on(
            &tx,
            key,
            sequence,
            revision,
            content_digest,
            observed_at_unix,
            complete,
            needs_rebuild,
        )?;
        tx.commit().map_err(backend)?;
        Ok(PersistFetchOutcome {
            inserted,
            duplicates,
            cursor: SyncCursor::new(
                key.clone(),
                sequence,
                Some(revision.clone()),
                content_digest.map(str::to_string),
                observed_at_unix,
                complete,
                needs_rebuild,
            ),
        })
    }

    async fn rebuild_staged(
        &self,
        key: &SyncCursorKey,
        events: &[RemoteEvent],
        revision: &SourceRevision,
        content_digest: Option<&str>,
        observed_at_unix: i64,
        complete: bool,
    ) -> Result<SyncCursor, OpStoreError> {
        check_sequences(events)?;
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx: Transaction<'_> = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        tx.execute(
            "DELETE FROM sync_staged_events \
             WHERE account = ?1 AND source_key = ?2 AND ref_name = ?3",
            params![key.account(), key.source_key(), key.ref_name()],
        )
        .map_err(backend)?;
        for event in events {
            // Fresh rows after the delete: an insert must land.
            insert_event_on(&tx, key, event)?;
        }
        let sequence = events.last().map_or(0, |event| event.sequence());
        // An incomplete snapshot leaves the rebuild flag set in the
        // persisted cursor: only a complete snapshot clears it.
        let needs_rebuild = !complete;
        upsert_cursor_on(
            &tx,
            key,
            sequence,
            revision,
            content_digest,
            observed_at_unix,
            complete,
            needs_rebuild,
        )?;
        tx.commit().map_err(backend)?;
        Ok(SyncCursor::new(
            key.clone(),
            sequence,
            Some(revision.clone()),
            content_digest.map(str::to_string),
            observed_at_unix,
            complete,
            needs_rebuild,
        ))
    }

    async fn purge_source(&self, account: &str, source_key: &str) -> Result<(), OpStoreError> {
        check_account(account)?;
        let source_key = canonical_source_key(source_key)?;
        let mut conn = self.conn.lock().map_err(|_| poisoned())?;
        let tx: Transaction<'_> = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(backend)?;
        tx.execute(
            "DELETE FROM sync_staged_events WHERE account = ?1 AND source_key = ?2",
            params![account, source_key],
        )
        .map_err(backend)?;
        tx.execute(
            "DELETE FROM sync_cursors WHERE account = ?1 AND source_key = ?2",
            params![account, source_key],
        )
        .map_err(backend)?;
        tx.commit().map_err(backend)?;
        Ok(())
    }
}
