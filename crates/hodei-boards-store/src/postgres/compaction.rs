//! Hosted journal compaction (schema version 5, HDB-391):
//! verified checkpoints and prefix purge of hosted journal
//! deltas, kept separate from audit rows and operation receipts.
//!
//! Compaction is two-phase so a cut is published only after its
//! restoration has been checked:
//!
//! 1. Prepare snapshots the derived replica state at one
//!    sequence — the published cut's items folded with the
//!    retained deltas up to that sequence — into checkpoint item
//!    rows plus a state hash. Preparing writes no journal event
//!    and moves no floor: an interruption here leaves the last
//!    published cut and every retained event untouched.
//! 2. Publish re-derives both paths inside one transaction under
//!    the scope's counter lock: the full retained log folded
//!    from the previous cut, and the checkpoint items folded
//!    with the deltas after it. Only when both hashes agree (and
//!    the checkpoint items still match the hash recorded at
//!    prepare time) does the same transaction mark the cut
//!    published, delete the superseded checkpoint rows below it
//!    and purge the delta events at or below its sequence. Any
//!    mismatch — or an interruption before commit — rolls the
//!    whole publish back: the previous cut stays the published
//!    one and no event is deleted.
//!
//! Invariants carried over from HDB-388/389/413:
//!
//! - The counter row is never reset or deleted: `last_sequence`
//!   only ever grows through publication, so sequences stay
//!   monotonic across a purge and the next publication continues
//!   at `head + 1`, never reissuing a purged sequence.
//! - The retained window stays a contiguous suffix: purge
//!   deletes only a prefix `[1, checkpoint]`, so
//!   `earliest_available` becomes `checkpoint + 1` (or
//!   `head + 1` when the cut reaches the head) and a cursor at
//!   the floor still resumes exactly at the first retained
//!   event, while a cursor behind the floor fails with
//!   [`OpStoreError::JournalCursorExpired`] and discards
//!   nothing.
//! - `rebuild_all` on the boards crate is unchanged and stays
//!   fail-closed: its certification requires a first page whose
//!   `earliest_available` is at most 1, so a purged scope whose
//!   client restarts from raw pages refuses with
//!   `IncompleteSnapshot` instead of silently accepting a
//!   truncated window. A purged scope resynchronizes from the
//!   published checkpoint instead (see
//!   [`PgOperationStore::published_hosted_journal_checkpoint`]):
//!   the checkpoint items are the replica state at the cut, and
//!   the retained deltas after it replay on top by sequence.
//! - The published floor is verified before it is folded:
//!   prepare and publish recompute the floor items' hash
//!   and refuse with
//!   [`OpStoreError::JournalCheckpointVerificationFailed`]
//!   on any mismatch, before folding a single delta, so a
//!   tampered floor can never be laundered into a verified
//!   cut and then purged over. Coherent tampering (items
//!   and stored hash rewritten together through direct
//!   database writes) remains undetectable by construction:
//!   this check covers partial corruption, not a writer who
//!   can rewrite both.
//! - Only `hosted_journal_events` rows are ever deleted here.
//!   Audit outbox rows and operation receipts live in other
//!   tables with their own retention: an old receipt still
//!   replays idempotently after its journal events were purged,
//!   and a prepared operation is untouched by compaction.

use std::collections::BTreeMap;

use sqlx::{PgConnection, Row};

use super::connection::backend;
use super::PgOperationStore;
use crate::journal::{canonical_source_key, check_ref_value, payload_hash, OpStoreError};

/// Summary of one prepared checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedJournalCheckpointInfo {
    /// Sequence the checkpoint snapshots (the state after this
    /// sequence was applied).
    pub sequence: u64,
    /// Hash of the canonical checkpoint state, as recorded at
    /// prepare time.
    pub state_hash: String,
    /// Whether this cut is already the published floor.
    pub published: bool,
    /// Number of live items in the checkpoint state.
    pub item_count: usize,
}

/// One item of a published checkpoint state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedJournalCheckpointItem {
    /// Visible item identifier inside the owning source.
    pub item_id: String,
    /// Item content at the checkpoint sequence.
    pub content: String,
}

/// The published restore point of a scope: replica state at the
/// cut plus retained deltas after it rebuild the head state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedJournalCheckpoint {
    /// Sequence the checkpoint snapshots.
    pub sequence: u64,
    /// Hash of the checkpoint state, recorded at prepare time.
    pub state_hash: String,
    /// Live items at the cut, ordered by item identifier.
    pub items: Vec<HostedJournalCheckpointItem>,
}

/// Outcome of publishing (and purging up to) one checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedJournalCompactionReport {
    /// Published cut sequence.
    pub checkpoint_sequence: u64,
    /// Hash of the published checkpoint state.
    pub state_hash: String,
    /// Delta events deleted by this publish (0 on an idempotent
    /// re-publish of the current cut).
    pub purged_events: u64,
    /// First sequence still retained after the purge.
    pub earliest_available: u64,
    /// Scope head sequence at publish time; the counter row is
    /// never reset, so publication continues from here.
    pub head: u64,
}

/// Canonical hash of a derived replica state: per-entry digests
/// over length-prefixed item/content pairs, combined in item
/// order (the map is a `BTreeMap`, so order is canonical).
fn state_hash(state: &BTreeMap<String, String>) -> String {
    let mut combined = String::new();
    for (item_id, content) in state {
        combined.push_str(&payload_hash(
            format!("{}:{item_id}:{}:{content}", item_id.len(), content.len()).as_bytes(),
        ));
        combined.push('|');
    }
    payload_hash(combined.as_bytes())
}

fn verification_failed(source_key: &str, ref_name: &str, sequence: u64) -> OpStoreError {
    OpStoreError::JournalCheckpointVerificationFailed {
        source_key: source_key.to_string(),
        ref_name: ref_name.to_string(),
        sequence,
    }
}

/// Ensures the scope's counter row exists and locks it for the
/// caller's transaction, returning the head sequence. The lock
/// serializes compaction against publication exactly as the
/// append path does, so the head is stable while a checkpoint
/// is prepared or verified.
async fn lock_counter(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
) -> Result<i64, OpStoreError> {
    sqlx::query(
        "INSERT INTO hosted_journal_counters (source_key, ref_name, last_sequence) \
         VALUES ($1, $2, 0) ON CONFLICT (source_key, ref_name) DO NOTHING",
    )
    .bind(source_key)
    .bind(ref_name)
    .execute(&mut *conn)
    .await
    .map_err(backend)?;
    let head: i64 = sqlx::query_scalar(
        "SELECT last_sequence FROM hosted_journal_counters \
         WHERE source_key = $1 AND ref_name = $2 FOR UPDATE",
    )
    .bind(source_key)
    .bind(ref_name)
    .fetch_one(&mut *conn)
    .await
    .map_err(backend)?;
    Ok(head)
}

/// Latest published cut sequence of the scope, when one exists.
async fn published_floor(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
) -> Result<Option<i64>, OpStoreError> {
    let floor: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(sequence) FROM hosted_journal_checkpoints \
         WHERE source_key = $1 AND ref_name = $2 AND published",
    )
    .bind(source_key)
    .bind(ref_name)
    .fetch_one(&mut *conn)
    .await
    .map_err(backend)?;
    Ok(floor.filter(|sequence| *sequence > 0))
}

/// Loads one checkpoint's stored items as a replica state.
async fn checkpoint_state(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
    sequence: i64,
) -> Result<BTreeMap<String, String>, OpStoreError> {
    let rows = sqlx::query(
        "SELECT item_id, content FROM hosted_journal_checkpoint_items \
         WHERE source_key = $1 AND ref_name = $2 AND checkpoint_sequence = $3 \
         ORDER BY item_id",
    )
    .bind(source_key)
    .bind(ref_name)
    .bind(sequence)
    .fetch_all(&mut *conn)
    .await
    .map_err(backend)?;
    let mut state = BTreeMap::new();
    for row in &rows {
        state.insert(row.get("item_id"), row.get("content"));
    }
    Ok(state)
}

/// Loads one checkpoint's items and verifies them against
/// the hash recorded at prepare time, failing closed with
/// [`OpStoreError::JournalCheckpointVerificationFailed`] for
/// that sequence on mismatch. Callers fold nothing until
/// this returns, so a tampered floor stops prepare and
/// publish before any delta is folded or any row is
/// written. A coherent rewrite of items and stored hash
/// together still verifies: direct database writes are
/// outside this integrity check.
async fn verified_checkpoint_state(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
    sequence: i64,
) -> Result<BTreeMap<String, String>, OpStoreError> {
    let state = checkpoint_state(conn, source_key, ref_name, sequence).await?;
    let stored_hash: String = sqlx::query_scalar(
        "SELECT state_hash FROM hosted_journal_checkpoints \
         WHERE source_key = $1 AND ref_name = $2 AND sequence = $3",
    )
    .bind(source_key)
    .bind(ref_name)
    .bind(sequence)
    .fetch_one(&mut *conn)
    .await
    .map_err(backend)?;
    if state_hash(&state) != stored_hash {
        return Err(verification_failed(
            source_key,
            ref_name,
            sequence.max(0) as u64,
        ));
    }
    Ok(state)
}

/// Folds the retained deltas `(after, up_to]` onto `state`,
/// requiring exact contiguity: every sequence in the range must
/// be present exactly once. Returns `None` on a hole or a bad
/// row, which callers treat as fail-closed.
async fn fold_range(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
    after: i64,
    up_to: i64,
    state: &mut BTreeMap<String, String>,
) -> Result<Option<()>, OpStoreError> {
    if up_to <= after {
        return Ok(Some(()));
    }
    let rows = sqlx::query(
        "SELECT sequence, item_id, kind, content FROM hosted_journal_events \
         WHERE source_key = $1 AND ref_name = $2 AND sequence > $3 AND sequence <= $4 \
         ORDER BY sequence",
    )
    .bind(source_key)
    .bind(ref_name)
    .bind(after)
    .bind(up_to)
    .fetch_all(&mut *conn)
    .await
    .map_err(backend)?;
    if rows.len() as i64 != up_to - after {
        return Ok(None);
    }
    let mut expected = after + 1;
    for row in &rows {
        let sequence: i64 = row.get("sequence");
        if sequence != expected {
            return Ok(None);
        }
        expected += 1;
        let item_id: String = row.get("item_id");
        let kind: String = row.get("kind");
        let content: Option<String> = row.get("content");
        match (kind.as_str(), content) {
            ("upsert", Some(content)) => {
                state.insert(item_id, content);
            }
            ("tombstone", None) => {
                state.remove(&item_id);
            }
            _ => return Ok(None),
        }
    }
    Ok(Some(()))
}

impl PgOperationStore {
    /// Prepares a checkpoint of the scope's derived replica
    /// state at `up_to_sequence` (the head when `None`): the
    /// published cut's items folded with the retained deltas up
    /// to that sequence, stored with its state hash for the
    /// publish-time verification.
    ///
    /// Preparing never publishes the cut and never deletes an
    /// event: interrupting after this call leaves the previous
    /// published cut and the full retained window exactly as
    /// they were. Re-preparing the same sequence rewrites the
    /// same deterministic state; preparing the already
    /// published sequence returns that cut unchanged.
    pub async fn prepare_hosted_journal_checkpoint(
        &self,
        source_key: &str,
        ref_name: &str,
        up_to_sequence: Option<u64>,
    ) -> Result<HostedJournalCheckpointInfo, OpStoreError> {
        self.ensure_writable().await?;
        let source_key = canonical_source_key(source_key)?;
        check_ref_value(ref_name, "refName")?;
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let head = lock_counter(&mut tx, &source_key, ref_name).await?;
        let floor = published_floor(&mut tx, &source_key, ref_name).await?;
        let target: i64 = match up_to_sequence {
            Some(sequence) => i64::try_from(sequence)
                .map_err(|_| OpStoreError::InvalidInput("journalCheckpointSequence"))?,
            None => head,
        };
        if target > head {
            return Err(OpStoreError::InvalidInput("journalCheckpointSequence"));
        }
        let floor_sequence = floor.unwrap_or(0);
        if target < floor_sequence {
            return Err(OpStoreError::InvalidInput("journalCheckpointFloor"));
        }
        if let Some(published_at) = floor.filter(|sequence| *sequence == target) {
            let state = checkpoint_state(&mut tx, &source_key, ref_name, published_at).await?;
            let stored_hash: String = sqlx::query_scalar(
                "SELECT state_hash FROM hosted_journal_checkpoints \
                 WHERE source_key = $1 AND ref_name = $2 AND sequence = $3",
            )
            .bind(&source_key)
            .bind(ref_name)
            .bind(published_at)
            .fetch_one(&mut *tx)
            .await
            .map_err(backend)?;
            tx.commit().await.map_err(backend)?;
            return Ok(HostedJournalCheckpointInfo {
                sequence: target.max(0) as u64,
                state_hash: stored_hash,
                published: true,
                item_count: state.len(),
            });
        }
        let mut state = match floor {
            Some(floor_sequence) => {
                verified_checkpoint_state(&mut tx, &source_key, ref_name, floor_sequence).await?
            }
            None => BTreeMap::new(),
        };
        if fold_range(
            &mut tx,
            &source_key,
            ref_name,
            floor_sequence,
            target,
            &mut state,
        )
        .await?
        .is_none()
        {
            return Err(backend("hosted journal events are not contiguous"));
        }
        let hash = state_hash(&state);
        sqlx::query(
            "INSERT INTO hosted_journal_checkpoints \
             (source_key, ref_name, sequence, state_hash, published) \
             VALUES ($1, $2, $3, $4, FALSE) \
             ON CONFLICT (source_key, ref_name, sequence) \
             DO UPDATE SET state_hash = EXCLUDED.state_hash",
        )
        .bind(&source_key)
        .bind(ref_name)
        .bind(target)
        .bind(&hash)
        .execute(&mut *tx)
        .await
        .map_err(backend)?;
        sqlx::query(
            "DELETE FROM hosted_journal_checkpoint_items \
             WHERE source_key = $1 AND ref_name = $2 AND checkpoint_sequence = $3",
        )
        .bind(&source_key)
        .bind(ref_name)
        .bind(target)
        .execute(&mut *tx)
        .await
        .map_err(backend)?;
        for (item_id, content) in &state {
            sqlx::query(
                "INSERT INTO hosted_journal_checkpoint_items \
                 (source_key, ref_name, checkpoint_sequence, item_id, content) \
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(&source_key)
            .bind(ref_name)
            .bind(target)
            .bind(item_id)
            .bind(content)
            .execute(&mut *tx)
            .await
            .map_err(backend)?;
        }
        tx.commit().await.map_err(backend)?;
        Ok(HostedJournalCheckpointInfo {
            sequence: target.max(0) as u64,
            state_hash: hash,
            published: false,
            item_count: state.len(),
        })
    }

    /// Publishes one prepared checkpoint: verifies its
    /// restoration against the retained log and, only on
    /// agreement, publishes the cut and purges the delta events
    /// at or below its sequence — all in one transaction under
    /// the scope's counter lock.
    ///
    /// Verification re-derives the head state twice (full log
    /// from the previous cut, and checkpoint items plus the
    /// deltas after the cut) and compares hashes, and also
    /// checks the stored items against the hash recorded at
    /// prepare time. A mismatch fails with
    /// [`OpStoreError::JournalCheckpointVerificationFailed`] and
    /// changes nothing: the previous published cut stays in
    /// force and every event stays retained. Publishing the
    /// already published cut is idempotent and purges nothing.
    /// The counter row is never updated here, so `last_sequence`
    /// — and with it every future sequence — is unaffected.
    pub async fn publish_hosted_journal_checkpoint(
        &self,
        source_key: &str,
        ref_name: &str,
        sequence: u64,
    ) -> Result<HostedJournalCompactionReport, OpStoreError> {
        self.ensure_writable().await?;
        let source_key = canonical_source_key(source_key)?;
        check_ref_value(ref_name, "refName")?;
        let target: i64 = i64::try_from(sequence)
            .map_err(|_| OpStoreError::InvalidInput("journalCheckpointSequence"))?;
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let head = lock_counter(&mut tx, &source_key, ref_name).await?;
        let row = sqlx::query(
            "SELECT state_hash, published FROM hosted_journal_checkpoints \
             WHERE source_key = $1 AND ref_name = $2 AND sequence = $3",
        )
        .bind(&source_key)
        .bind(ref_name)
        .bind(target)
        .fetch_optional(&mut *tx)
        .await
        .map_err(backend)?;
        let Some(row) = row else {
            return Err(OpStoreError::InvalidInput("journalCheckpoint"));
        };
        let stored_hash: String = row.get("state_hash");
        let already_published: bool = row.get("published");
        let floor = published_floor(&mut tx, &source_key, ref_name).await?;
        let floor_sequence = floor.unwrap_or(0);
        if already_published && floor_sequence >= target {
            let earliest: Option<i64> = sqlx::query_scalar(
                "SELECT MIN(sequence) FROM hosted_journal_events \
                 WHERE source_key = $1 AND ref_name = $2",
            )
            .bind(&source_key)
            .bind(ref_name)
            .fetch_one(&mut *tx)
            .await
            .map_err(backend)?;
            let earliest_available = earliest.unwrap_or(head + 1).max(1) as u64;
            tx.commit().await.map_err(backend)?;
            return Ok(HostedJournalCompactionReport {
                checkpoint_sequence: target.max(0) as u64,
                state_hash: stored_hash,
                purged_events: 0,
                earliest_available,
                head: head.max(0) as u64,
            });
        }
        if target > head {
            return Err(OpStoreError::InvalidInput("journalCheckpointSequence"));
        }
        if target < floor_sequence {
            return Err(OpStoreError::InvalidInput("journalCheckpointFloor"));
        }
        // Verify the restoration before anything changes: the
        // checkpoint items must still hash to the prepare-time
        // digest, and checkpoint + retained deltas after the
        // cut must reproduce the full-log head state exactly.
        let base_state = match floor {
            Some(floor_sequence) => {
                verified_checkpoint_state(&mut tx, &source_key, ref_name, floor_sequence).await?
            }
            None => BTreeMap::new(),
        };
        let checkpoint_items = checkpoint_state(&mut tx, &source_key, ref_name, target).await?;
        let failed = || verification_failed(&source_key, ref_name, sequence);
        if state_hash(&checkpoint_items) != stored_hash {
            return Err(failed());
        }
        let mut full_state = base_state.clone();
        if fold_range(
            &mut tx,
            &source_key,
            ref_name,
            floor_sequence,
            head,
            &mut full_state,
        )
        .await?
        .is_none()
        {
            return Err(failed());
        }
        let mut restored_state = checkpoint_items;
        if fold_range(
            &mut tx,
            &source_key,
            ref_name,
            target,
            head,
            &mut restored_state,
        )
        .await?
        .is_none()
        {
            return Err(failed());
        }
        if full_state != restored_state || state_hash(&restored_state) != state_hash(&full_state) {
            return Err(failed());
        }
        // Verified: publish the cut and purge exactly the delta
        // prefix it covers, in this same transaction. Events
        // after the cut, audit rows, receipts and the counter
        // row are untouched.
        let purged = sqlx::query(
            "DELETE FROM hosted_journal_events \
             WHERE source_key = $1 AND ref_name = $2 AND sequence <= $3",
        )
        .bind(&source_key)
        .bind(ref_name)
        .bind(target)
        .execute(&mut *tx)
        .await
        .map_err(backend)?
        .rows_affected();
        sqlx::query(
            "DELETE FROM hosted_journal_checkpoint_items \
             WHERE source_key = $1 AND ref_name = $2 AND checkpoint_sequence < $3",
        )
        .bind(&source_key)
        .bind(ref_name)
        .bind(target)
        .execute(&mut *tx)
        .await
        .map_err(backend)?;
        sqlx::query(
            "DELETE FROM hosted_journal_checkpoints \
             WHERE source_key = $1 AND ref_name = $2 AND sequence < $3",
        )
        .bind(&source_key)
        .bind(ref_name)
        .bind(target)
        .execute(&mut *tx)
        .await
        .map_err(backend)?;
        sqlx::query(
            "UPDATE hosted_journal_checkpoints SET published = TRUE \
             WHERE source_key = $1 AND ref_name = $2 AND sequence = $3",
        )
        .bind(&source_key)
        .bind(ref_name)
        .bind(target)
        .execute(&mut *tx)
        .await
        .map_err(backend)?;
        tx.commit().await.map_err(backend)?;
        Ok(HostedJournalCompactionReport {
            checkpoint_sequence: target.max(0) as u64,
            state_hash: stored_hash,
            purged_events: purged,
            earliest_available: (target + 1).max(1) as u64,
            head: head.max(0) as u64,
        })
    }

    /// Compacts the scope in one call: prepares a checkpoint
    /// (at the head when `up_to_sequence` is `None`) and
    /// publishes it with prefix purge. The two phases keep
    /// their separate guarantees — an interruption between
    /// them behaves exactly like stopping after
    /// [`Self::prepare_hosted_journal_checkpoint`].
    pub async fn compact_hosted_journal(
        &self,
        source_key: &str,
        ref_name: &str,
        up_to_sequence: Option<u64>,
    ) -> Result<HostedJournalCompactionReport, OpStoreError> {
        let info = self
            .prepare_hosted_journal_checkpoint(source_key, ref_name, up_to_sequence)
            .await?;
        self.publish_hosted_journal_checkpoint(source_key, ref_name, info.sequence)
            .await
    }

    /// Reads the scope's published restore point, when one
    /// exists: the checkpoint items (replica state at the cut)
    /// in item order, from one snapshot statement so the header
    /// and items describe the same cut even while a compaction
    /// publishes concurrently. The items are verified against
    /// the stored hash before being handed out: a tampered
    /// floor fails closed with
    /// [`OpStoreError::JournalCheckpointVerificationFailed`]
    /// instead of returning a state that no longer matches
    /// its recorded digest. Returns `None` before the first
    /// publish.
    pub async fn published_hosted_journal_checkpoint(
        &self,
        source_key: &str,
        ref_name: &str,
    ) -> Result<Option<HostedJournalCheckpoint>, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        check_ref_value(ref_name, "refName")?;
        let rows = sqlx::query(
            "SELECT c.sequence, c.state_hash, i.item_id, i.content \
             FROM hosted_journal_checkpoints c \
             LEFT JOIN hosted_journal_checkpoint_items i \
               ON i.source_key = c.source_key AND i.ref_name = c.ref_name \
              AND i.checkpoint_sequence = c.sequence \
             WHERE c.source_key = $1 AND c.ref_name = $2 AND c.published \
               AND c.sequence = (SELECT MAX(sequence) FROM hosted_journal_checkpoints \
                                 WHERE source_key = $1 AND ref_name = $2 AND published) \
             ORDER BY i.item_id",
        )
        .bind(&source_key)
        .bind(ref_name)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        let Some(first) = rows.first() else {
            return Ok(None);
        };
        let sequence: i64 = first.get("sequence");
        let state_hash_value: String = first.get("state_hash");
        let mut items = Vec::new();
        for row in &rows {
            let item_id: Option<String> = row.get("item_id");
            let content: Option<String> = row.get("content");
            if let (Some(item_id), Some(content)) = (item_id, content) {
                items.push(HostedJournalCheckpointItem { item_id, content });
            }
        }
        let restored: BTreeMap<String, String> = items
            .iter()
            .map(|item| (item.item_id.clone(), item.content.clone()))
            .collect();
        if state_hash(&restored) != state_hash_value {
            return Err(verification_failed(
                &source_key,
                ref_name,
                sequence.max(0) as u64,
            ));
        }
        Ok(Some(HostedJournalCheckpoint {
            sequence: sequence.max(0) as u64,
            state_hash: state_hash_value,
            items,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state_of(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(item, content)| (item.to_string(), content.to_string()))
            .collect()
    }

    #[test]
    fn state_hash_is_order_independent_and_content_sensitive() {
        let forward = state_hash(&state_of(&[("a", "1"), ("b", "2")]));
        let reversed = state_hash(&state_of(&[("b", "2"), ("a", "1")]));
        assert_eq!(forward, reversed);
        assert_ne!(forward, state_hash(&state_of(&[("a", "1"), ("b", "3")])));
        assert_ne!(forward, state_hash(&state_of(&[("a", "1")])));
        assert_ne!(
            state_hash(&state_of(&[("ab", "c")])),
            state_hash(&state_of(&[("a", "bc")]))
        );
        assert_eq!(state_hash(&BTreeMap::new()), payload_hash(b""));
    }
}
