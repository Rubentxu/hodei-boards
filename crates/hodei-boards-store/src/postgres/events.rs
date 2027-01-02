//! Durable hosted journal events (schema version 3): ordered
//! incremental pages over the hosted journal, kept separate from
//! the client SQLite sync staging in [`crate::sync`].
//!
//! Publication assigns the per-(source, ref) sequence inside the
//! publishing transaction: the counter row for the scope is locked
//! with `SELECT ... FOR UPDATE`, sequences are handed out from it
//! and the event rows are inserted in the same transaction, so the
//! counter lock is held until commit. Concurrent writers therefore
//! serialize per scope, sequences are contiguous in commit order,
//! and a rolled-back publication restores the counter with its
//! rows: it publishes no event and leaves no gap a later reader
//! could skip over. (A plain `BIGSERIAL` would assign the sequence
//! at insert time, letting a late committer land below a cursor a
//! reader already advanced past; the locked counter exists to
//! close exactly that hole.)
//!
//! Reads are keyset pages over one snapshot statement: rows
//! strictly after the cursor sequence, in sequence order, bounded
//! by `LIMIT`. The cursor is an opaque token bound to its source
//! and ref by signature (the hosted-events pattern of
//! `v1.{seq}.{signature}`, with the scope standing in for the
//! principal/account/revision binding of that layer):
//! authorization to read a scope remains the caller's decision,
//! while a cursor minted for another scope — or tampered with —
//! fails uniformly with
//! [`OpStoreError::InvalidJournalCursor`] and reads nothing. A
//! cursor behind the retained window fails with
//! [`OpStoreError::JournalCursorExpired`]: the caller must
//! resynchronize from a full snapshot, and the refused read is a
//! pure `SELECT` that discards nothing.

use hodei_boards_core::{FederationModelError, RemoteEvent};
use sqlx::Row;

use super::connection::backend;
use super::PgOperationStore;
use crate::journal::{canonical_source_key, check_ref_value, payload_hash, OpStoreError};

/// Maximum events one hosted journal page (or one publication
/// batch) may carry. Pages are keyset reads, so the bound keeps a
/// single page's memory and payload size finite.
pub const MAX_HOSTED_JOURNAL_PAGE_SIZE: usize = 1000;

/// Kind of one hosted journal event to publish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostedJournalEventKind {
    /// The item was created or changed; `content` is its new body.
    Upsert {
        /// Item content payload (core fetch bounds apply).
        content: String,
    },
    /// The item was removed.
    Tombstone,
}

/// One hosted journal event offered for publication.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedJournalEventInput {
    /// Visible item identifier inside the owning source.
    pub item_id: String,
    /// Whether the event creates/changes or removes the item.
    pub kind: HostedJournalEventKind,
}

/// One ordered page of hosted journal events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedJournalPage {
    /// Events strictly after the presented cursor, in sequence
    /// order (upserts and tombstones alike).
    pub events: Vec<RemoteEvent>,
    /// Opaque resume token for the last returned event, bound to
    /// this source and ref; `None` on an empty page (caught up).
    pub next_cursor: Option<String>,
    /// First sequence still retained for this scope (1 before any
    /// retention, `last + 1` when every event was purged).
    pub earliest_available: u64,
}

fn cursor_signature(source_key: &str, ref_name: &str, sequence: u64) -> String {
    payload_hash(format!("{source_key}|{ref_name}|{sequence}").as_bytes())
}

fn issue_cursor(source_key: &str, ref_name: &str, sequence: u64) -> String {
    format!(
        "v1.{sequence}.{}",
        cursor_signature(source_key, ref_name, sequence)
    )
}

/// Parses and scope-checks one opaque cursor. Every failure mode —
/// malformed shape, tampered sequence, foreign source or ref —
/// returns the same fieldless error, so a refused cursor reveals
/// nothing about the scope it was presented against.
fn parse_cursor(source_key: &str, ref_name: &str, token: &str) -> Result<u64, OpStoreError> {
    let invalid = || OpStoreError::InvalidJournalCursor;
    let mut parts = token.split('.');
    let (version, seq_raw, signature) = (parts.next(), parts.next(), parts.next());
    if version != Some("v1") || parts.next().is_some() {
        return Err(invalid());
    }
    let (Some(seq_raw), Some(signature)) = (seq_raw, signature) else {
        return Err(invalid());
    };
    let sequence: u64 = seq_raw.parse().map_err(|_| invalid())?;
    if sequence == 0 || sequence > i64::MAX as u64 {
        return Err(invalid());
    }
    if signature != cursor_signature(source_key, ref_name, sequence) {
        return Err(invalid());
    }
    Ok(sequence)
}

/// Validates one publication input through the core remote-event
/// constructor, so hosted events carry exactly the bounds a
/// fetched page validates on the client side.
fn validate_input(input: &HostedJournalEventInput) -> Result<(), OpStoreError> {
    let built = match &input.kind {
        HostedJournalEventKind::Upsert { content } => {
            RemoteEvent::upsert(1, input.item_id.clone(), content.clone())
        }
        HostedJournalEventKind::Tombstone => RemoteEvent::tombstone(1, input.item_id.clone()),
    };
    built.map_err(|error| match error {
        FederationModelError::InvalidFetchPage(field) => OpStoreError::InvalidInput(match field {
            "itemId" => "journalEventItem",
            "content" => "journalEventContent",
            _ => "journalEvent",
        }),
        _ => OpStoreError::InvalidInput("journalEvent"),
    })?;
    Ok(())
}

impl PgOperationStore {
    /// Publishes one batch of hosted journal events for a source
    /// and ref in a single transaction and returns the assigned
    /// per-scope sequences in input order.
    ///
    /// The scope's counter row is locked for the transaction, so
    /// concurrent publications serialize and receive contiguous
    /// sequences in commit order. If the transaction rolls back,
    /// the counter increment and every event row roll back with
    /// it: no event becomes visible and no sequence is consumed.
    /// An empty or oversized batch, or an event outside the core
    /// bounds, refuses before any row is written.
    pub async fn append_hosted_journal_events(
        &self,
        source_key: &str,
        ref_name: &str,
        events: &[HostedJournalEventInput],
    ) -> Result<Vec<u64>, OpStoreError> {
        self.ensure_writable().await?;
        let source_key = canonical_source_key(source_key)?;
        check_ref_value(ref_name, "refName")?;
        if events.is_empty() || events.len() > MAX_HOSTED_JOURNAL_PAGE_SIZE {
            return Err(OpStoreError::InvalidInput("journalEventBatch"));
        }
        for event in events {
            validate_input(event)?;
        }
        let mut tx = self.pool.begin().await.map_err(backend)?;
        sqlx::query(
            "INSERT INTO hosted_journal_counters (source_key, ref_name, last_sequence) \
             VALUES ($1, $2, 0) ON CONFLICT (source_key, ref_name) DO NOTHING",
        )
        .bind(&source_key)
        .bind(ref_name)
        .execute(&mut *tx)
        .await
        .map_err(backend)?;
        let last_sequence: i64 = sqlx::query_scalar(
            "SELECT last_sequence FROM hosted_journal_counters \
             WHERE source_key = $1 AND ref_name = $2 FOR UPDATE",
        )
        .bind(&source_key)
        .bind(ref_name)
        .fetch_one(&mut *tx)
        .await
        .map_err(backend)?;
        let batch_len = i64::try_from(events.len())
            .map_err(|_| OpStoreError::InvalidInput("journalEventBatch"))?;
        let new_last = last_sequence
            .checked_add(batch_len)
            .ok_or_else(|| backend("hosted journal sequence overflow"))?;
        sqlx::query(
            "UPDATE hosted_journal_counters SET last_sequence = $3 \
             WHERE source_key = $1 AND ref_name = $2",
        )
        .bind(&source_key)
        .bind(ref_name)
        .bind(new_last)
        .execute(&mut *tx)
        .await
        .map_err(backend)?;
        let mut assigned = Vec::with_capacity(events.len());
        for (offset, event) in events.iter().enumerate() {
            let sequence = last_sequence + 1 + offset as i64;
            let (kind, content) = match &event.kind {
                HostedJournalEventKind::Upsert { content } => ("upsert", Some(content.as_str())),
                HostedJournalEventKind::Tombstone => ("tombstone", None),
            };
            sqlx::query(
                "INSERT INTO hosted_journal_events \
                 (source_key, ref_name, sequence, item_id, kind, content) \
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(&source_key)
            .bind(ref_name)
            .bind(sequence)
            .bind(&event.item_id)
            .bind(kind)
            .bind(content)
            .execute(&mut *tx)
            .await
            .map_err(backend)?;
            assigned.push(sequence.max(0) as u64);
        }
        tx.commit().await.map_err(backend)?;
        Ok(assigned)
    }

    /// Reads one ordered page of hosted journal events for a
    /// source and ref strictly after `cursor` (`None` reads from
    /// the first retained sequence), at most `limit` events.
    ///
    /// The page and the retained-window bound come from one SQL
    /// statement, so both describe the same snapshot even while a
    /// writer commits concurrently: a reader never sees a hole
    /// where an in-flight publication will land, because
    /// sequences only exist once their transaction commits. The
    /// read is a pure `SELECT` — it never deletes or advances
    /// anything, so a refused cursor discards no pending event.
    ///
    /// Fails with [`OpStoreError::InvalidJournalCursor`] when the
    /// cursor is malformed, tampered, or bound to another source
    /// or ref (nothing is read or revealed), and with
    /// [`OpStoreError::JournalCursorExpired`] when the cursor
    /// precedes the retained window and a full resynchronization
    /// must replace the incremental resume.
    pub async fn hosted_journal_page(
        &self,
        source_key: &str,
        ref_name: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<HostedJournalPage, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        check_ref_value(ref_name, "refName")?;
        if limit == 0 || limit > MAX_HOSTED_JOURNAL_PAGE_SIZE {
            return Err(OpStoreError::InvalidInput("journalPageSize"));
        }
        let after: u64 = match cursor {
            None => 0,
            Some(token) => parse_cursor(&source_key, ref_name, token)?,
        };
        let rows = sqlx::query(
            "WITH bounds AS (\
                 SELECT COALESCE(\
                     (SELECT MIN(sequence) FROM hosted_journal_events \
                      WHERE source_key = $1 AND ref_name = $2),\
                     COALESCE((SELECT last_sequence FROM hosted_journal_counters \
                               WHERE source_key = $1 AND ref_name = $2), 0) + 1\
                 ) AS earliest_available\
             ), page AS (\
                 SELECT sequence, item_id, kind, content \
                 FROM hosted_journal_events \
                 WHERE source_key = $1 AND ref_name = $2 AND sequence > $3 \
                 ORDER BY sequence LIMIT $4\
             ) \
             SELECT b.earliest_available, p.sequence, p.item_id, p.kind, p.content \
             FROM bounds b LEFT JOIN page p ON TRUE ORDER BY p.sequence",
        )
        .bind(&source_key)
        .bind(ref_name)
        .bind(after as i64)
        .bind(limit as i64)
        .fetch_all(&self.pool)
        .await
        .map_err(backend)?;
        let earliest_available: i64 = rows
            .first()
            .map(|row| row.get("earliest_available"))
            .unwrap_or(1);
        let earliest_available = earliest_available.max(1) as u64;
        if after > 0 && after + 1 < earliest_available {
            return Err(OpStoreError::JournalCursorExpired { earliest_available });
        }
        let mut events = Vec::new();
        for row in &rows {
            let Some(sequence) = row.get::<Option<i64>, _>("sequence") else {
                continue;
            };
            let item_id: String = row.get("item_id");
            let kind: String = row.get("kind");
            let content: Option<String> = row.get("content");
            let event = match (kind.as_str(), content) {
                ("upsert", Some(content)) => {
                    RemoteEvent::upsert(sequence.max(0) as u64, item_id, content)
                }
                ("tombstone", None) => RemoteEvent::tombstone(sequence.max(0) as u64, item_id),
                _ => return Err(backend("bad hosted journal event row")),
            }
            .map_err(|_| backend("bad hosted journal event row"))?;
            events.push(event);
        }
        let next_cursor = events
            .last()
            .map(|event| issue_cursor(&source_key, ref_name, event.sequence()));
        Ok(HostedJournalPage {
            events,
            next_cursor,
            earliest_available,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "hrn:hodei:boards:global:acme:BacklogSource/journal-cursor";
    const OTHER_SRC: &str = "hrn:hodei:boards:global:globex:BacklogSource/journal-cursor";
    const REF: &str = "refs/heads/main";

    #[test]
    fn cursor_roundtrips_its_own_scope() {
        let token = issue_cursor(SRC, REF, 41);
        assert_eq!(parse_cursor(SRC, REF, &token), Ok(41));
        assert!(token.starts_with("v1.41."));
    }

    #[test]
    fn foreign_or_tampered_cursor_fails_uniformly() {
        let token = issue_cursor(SRC, REF, 41);
        // Minted for another account's source, or another ref.
        assert_eq!(
            parse_cursor(OTHER_SRC, REF, &token),
            Err(OpStoreError::InvalidJournalCursor)
        );
        assert_eq!(
            parse_cursor(SRC, "refs/heads/other", &token),
            Err(OpStoreError::InvalidJournalCursor)
        );
        // Sequence rewritten under the original signature.
        let tampered = token.replacen(".41.", ".42.", 1);
        assert_eq!(
            parse_cursor(SRC, REF, &tampered),
            Err(OpStoreError::InvalidJournalCursor)
        );
        // Signature rewritten under the original sequence.
        let forged = format!("v1.41.{}", "0".repeat(64));
        assert_eq!(
            parse_cursor(SRC, REF, &forged),
            Err(OpStoreError::InvalidJournalCursor)
        );
    }

    #[test]
    fn malformed_cursor_shapes_fail_uniformly() {
        for token in [
            "",
            "v1",
            "v1.41",
            "v2.41.abcdef",
            "v1.41.abcdef.extra",
            "v1.notanumber.abcdef",
            "v1.0.abcdef",
            "v1.-1.abcdef",
            "v1.9223372036854775808.abcdef",
            ".41.abcdef",
        ] {
            assert_eq!(
                parse_cursor(SRC, REF, token),
                Err(OpStoreError::InvalidJournalCursor),
                "token {token:?}"
            );
        }
    }

    #[test]
    fn publication_input_validation_reuses_core_bounds() {
        let item = |item_id: &str, content: &str| HostedJournalEventInput {
            item_id: item_id.to_string(),
            kind: HostedJournalEventKind::Upsert {
                content: content.to_string(),
            },
        };
        assert!(validate_input(&item("HDB-1", "body")).is_ok());
        assert!(validate_input(&item("bad id", "body")).is_err());
        assert!(validate_input(&item("a::b", "body")).is_err());
        assert!(validate_input(&item("HDB-1", "")).is_err());
        assert!(validate_input(&HostedJournalEventInput {
            item_id: "HDB-1".to_string(),
            kind: HostedJournalEventKind::Tombstone,
        })
        .is_ok());
    }
}
