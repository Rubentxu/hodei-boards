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
//! and ref by a keyed signature (the hosted-events pattern of
//! `v1.{seq}.{signature}` from the boards crate, with the scope
//! standing in for the principal/account/revision binding of that
//! layer): the signature is `sha256(secret|source|ref|seq)`,
//! where the secret is this store's journal cursor secret —
//! generated per process with the same derivation as the hosted
//! pattern unless composition injects one via
//! [`PgOperationStore::with_journal_cursor_secret`]. Recomputing
//! the plain `sha256(source|ref|seq)` without the secret never
//! validates, and a cursor minted under another secret is refused
//! here, so the signature is a forgery barrier, not accidental
//! integrity. It is still not the read authorization itself: who
//! may read a scope remains the boards layer's decision
//! (`can_read_source` there), while a cursor minted for another
//! scope — or tampered with — fails uniformly with
//! [`OpStoreError::InvalidJournalCursor`] and reads nothing. A
//! cursor behind the retained window fails with
//! [`OpStoreError::JournalCursorExpired`]: the caller must
//! resynchronize from a full snapshot, and the refused read is a
//! pure `SELECT` that discards nothing. An empty page at the head
//! still issues a cursor naming the head sequence (the hosted
//! pattern's always-issue-a-cursor rule), so a poller that keeps
//! only `next_cursor` resumes without repeating events;
//! `next_cursor` is `None` only when nothing was ever published
//! for the scope, and pollers stop on an empty page.

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_core::{FederationModelError, RemoteEvent};
use sqlx::{PgConnection, Row};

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
    /// Opaque resume token bound to this source and ref: for the
    /// last returned event, or — on an empty page at the head —
    /// for the head sequence itself, so keeping only this token
    /// resumes without repeating events. `None` only when nothing
    /// was ever published for the scope. Pollers stop on an empty
    /// page, not on a missing cursor.
    pub next_cursor: Option<String>,
    /// First sequence still retained for this scope (1 before any
    /// retention, `last + 1` when every event was purged).
    pub earliest_available: u64,
}

/// Generates a per-process journal cursor secret with the same
/// derivation as the hosted cursor secret of the boards crate
/// (`crates/hodei-boards/src/hosted/events.rs`): the store crate
/// cannot depend on the boards crate, so the derivation is
/// duplicated here rather than shared. Cursors minted under a
/// generated secret are not portable across restarts; a reconnect
/// after restart resynchronizes without a cursor, fail-closed.
fn generate_journal_cursor_secret() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    payload_hash(format!("{nanos}:{}:{sequence}", std::process::id()).as_bytes())
}

/// The process-wide default journal cursor secret: every store
/// opened without an explicit secret in this process shares it,
/// mirroring the per-process hosted cursor secret.
pub(super) fn default_journal_cursor_secret() -> String {
    static SECRET: OnceLock<String> = OnceLock::new();
    SECRET.get_or_init(generate_journal_cursor_secret).clone()
}

/// Constant-time equality for equal-length signatures, duplicating
/// the local pattern of the boards crate's team server instead of
/// adding a dependency: with a keyed signature, a timing oracle
/// over prefixes cannot guide a forgery.
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for index in 0..left.len() {
        diff |= left[index] ^ right[index];
    }
    diff == 0
}

fn cursor_signature(secret: &str, source_key: &str, ref_name: &str, sequence: u64) -> String {
    payload_hash(format!("{secret}|{source_key}|{ref_name}|{sequence}").as_bytes())
}

fn issue_cursor(secret: &str, source_key: &str, ref_name: &str, sequence: u64) -> String {
    format!(
        "v1.{sequence}.{}",
        cursor_signature(secret, source_key, ref_name, sequence)
    )
}

/// Parses and scope-checks one opaque cursor. Every failure mode —
/// malformed shape, tampered sequence, foreign source or ref —
/// returns the same fieldless error, so a refused cursor reveals
/// nothing about the scope it was presented against.
fn parse_cursor(
    secret: &str,
    source_key: &str,
    ref_name: &str,
    token: &str,
) -> Result<u64, OpStoreError> {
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
    let expected = cursor_signature(secret, source_key, ref_name, sequence);
    if !constant_time_eq(signature.as_bytes(), expected.as_bytes()) {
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

/// Validates one publication batch before any transaction opens:
/// non-empty, within the page bound, and every event inside the
/// core remote-event bounds. Shared by the standalone publication
/// and the confirm-and-publish seam so both refuse the same
/// batches before writing a row.
pub(super) fn validate_batch(events: &[HostedJournalEventInput]) -> Result<(), OpStoreError> {
    if events.is_empty() || events.len() > MAX_HOSTED_JOURNAL_PAGE_SIZE {
        return Err(OpStoreError::InvalidInput("journalEventBatch"));
    }
    for event in events {
        validate_input(event)?;
    }
    Ok(())
}

/// Appends one already-validated batch inside the caller's
/// transaction and returns the assigned per-scope sequences in
/// input order. The caller owns begin and commit: the counter
/// lock taken here is held until the caller's transaction ends,
/// so a caller that confirms an operation in the same
/// transaction publishes the mutation and its journal events
/// together or not at all. `source_key` must already be the
/// canonical key; validation is the caller's job (see
/// [`validate_batch`]).
pub(super) async fn append_journal_events_on(
    conn: &mut PgConnection,
    source_key: &str,
    ref_name: &str,
    events: &[HostedJournalEventInput],
) -> Result<Vec<u64>, OpStoreError> {
    sqlx::query(
        "INSERT INTO hosted_journal_counters (source_key, ref_name, last_sequence) \
         VALUES ($1, $2, 0) ON CONFLICT (source_key, ref_name) DO NOTHING",
    )
    .bind(source_key)
    .bind(ref_name)
    .execute(&mut *conn)
    .await
    .map_err(backend)?;
    let last_sequence: i64 = sqlx::query_scalar(
        "SELECT last_sequence FROM hosted_journal_counters \
         WHERE source_key = $1 AND ref_name = $2 FOR UPDATE",
    )
    .bind(source_key)
    .bind(ref_name)
    .fetch_one(&mut *conn)
    .await
    .map_err(backend)?;
    let batch_len =
        i64::try_from(events.len()).map_err(|_| OpStoreError::InvalidInput("journalEventBatch"))?;
    let new_last = last_sequence
        .checked_add(batch_len)
        .ok_or_else(|| backend("hosted journal sequence overflow"))?;
    sqlx::query(
        "UPDATE hosted_journal_counters SET last_sequence = $3 \
         WHERE source_key = $1 AND ref_name = $2",
    )
    .bind(source_key)
    .bind(ref_name)
    .bind(new_last)
    .execute(&mut *conn)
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
        .bind(source_key)
        .bind(ref_name)
        .bind(sequence)
        .bind(&event.item_id)
        .bind(kind)
        .bind(content)
        .execute(&mut *conn)
        .await
        .map_err(backend)?;
        assigned.push(sequence.max(0) as u64);
    }
    Ok(assigned)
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
        validate_batch(events)?;
        let mut tx = self.pool.begin().await.map_err(backend)?;
        let assigned = append_journal_events_on(&mut tx, &source_key, ref_name, events).await?;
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
        let after: u64 = match cursor {
            None => 0,
            Some(token) => parse_cursor(&self.journal_cursor_secret, &source_key, ref_name, token)?,
        };
        self.hosted_journal_page_after(&source_key, ref_name, after, limit)
            .await
    }

    /// Reads one ordered page strictly after a numeric sequence
    /// number, for the authenticated sync HTTP profile whose
    /// client cursor is the persisted sequence itself. This is
    /// the same snapshot query as [`Self::hosted_journal_page`]
    /// without the opaque-cursor forgery barrier: presenting a
    /// sequence reveals nothing beyond the page, and who may read
    /// the scope remains the caller's authorization decision.
    /// Fails with [`OpStoreError::JournalCursorExpired`] when
    /// `after_sequence` precedes the retained window.
    pub async fn hosted_journal_page_after(
        &self,
        source_key: &str,
        ref_name: &str,
        after_sequence: u64,
        limit: usize,
    ) -> Result<HostedJournalPage, OpStoreError> {
        let source_key = canonical_source_key(source_key)?;
        check_ref_value(ref_name, "refName")?;
        if limit == 0 || limit > MAX_HOSTED_JOURNAL_PAGE_SIZE {
            return Err(OpStoreError::InvalidInput("journalPageSize"));
        }
        let after = after_sequence;
        let rows = sqlx::query(
            "WITH bounds AS (\
                 SELECT COALESCE(\
                     (SELECT MIN(sequence) FROM hosted_journal_events \
                      WHERE source_key = $1 AND ref_name = $2),\
                     COALESCE((SELECT last_sequence FROM hosted_journal_counters \
                               WHERE source_key = $1 AND ref_name = $2), 0) + 1\
                 ) AS earliest_available\
             ), head AS (\
                 SELECT GREATEST(\
                     COALESCE((SELECT MAX(sequence) FROM hosted_journal_events \
                      WHERE source_key = $1 AND ref_name = $2), 0),\
                     COALESCE((SELECT last_sequence FROM hosted_journal_counters \
                      WHERE source_key = $1 AND ref_name = $2), 0)\
                 ) AS head_available\
             ), page AS (
                 SELECT sequence, item_id, kind, content \
                 FROM hosted_journal_events \
                 WHERE source_key = $1 AND ref_name = $2 AND sequence > $3 \
                 ORDER BY sequence LIMIT $4\
             ) \
             SELECT b.earliest_available, h.head_available, p.sequence, p.item_id, p.kind, p.content \
             FROM bounds b CROSS JOIN head h LEFT JOIN page p ON TRUE ORDER BY p.sequence",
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
        let head_available: i64 = rows
            .first()
            .map(|row| row.get("head_available"))
            .unwrap_or(0);
        let head_available = head_available.max(0) as u64;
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
        // An empty page at (or beyond) the head re-issues the head
        // cursor instead of discarding the caller's position: the
        // resume sequence never moves backwards, and a poller that
        // keeps only `next_cursor` repeats nothing. `None` remains
        // only for a scope where nothing was ever published.
        let next_cursor = match events.last() {
            Some(event) => Some(issue_cursor(
                &self.journal_cursor_secret,
                &source_key,
                ref_name,
                event.sequence(),
            )),
            None => {
                let head = head_available.max(after);
                (head > 0)
                    .then(|| issue_cursor(&self.journal_cursor_secret, &source_key, ref_name, head))
            }
        };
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
    const SECRET: &str = "unit-test-cursor-secret-a";
    const OTHER_SECRET: &str = "unit-test-cursor-secret-b";

    #[test]
    fn cursor_roundtrips_its_own_scope() {
        let token = issue_cursor(SECRET, SRC, REF, 41);
        assert_eq!(parse_cursor(SECRET, SRC, REF, &token), Ok(41));
        assert!(token.starts_with("v1.41."));
    }

    #[test]
    fn forgery_without_the_secret_fails() {
        // The pre-keying forgery: recompute the plain unkeyed
        // `sha256(source|ref|seq)` from the public format and
        // scope names alone. Without the secret it must not
        // validate — nor must the empty-secret recompute, which
        // `with_journal_cursor_secret` also refuses to bind.
        let unkeyed = payload_hash(format!("{SRC}|{REF}|41").as_bytes());
        let forged_unkeyed = format!("v1.41.{unkeyed}");
        assert_eq!(
            parse_cursor(SECRET, SRC, REF, &forged_unkeyed),
            Err(OpStoreError::InvalidJournalCursor)
        );
        let empty_secret = payload_hash(format!("|{SRC}|{REF}|41").as_bytes());
        let forged_empty = format!("v1.41.{empty_secret}");
        assert_eq!(
            parse_cursor(SECRET, SRC, REF, &forged_empty),
            Err(OpStoreError::InvalidJournalCursor)
        );
    }

    #[test]
    fn cursor_minted_under_another_secret_fails() {
        let token = issue_cursor(OTHER_SECRET, SRC, REF, 41);
        assert_eq!(
            parse_cursor(SECRET, SRC, REF, &token),
            Err(OpStoreError::InvalidJournalCursor)
        );
        assert_eq!(parse_cursor(OTHER_SECRET, SRC, REF, &token), Ok(41));
    }

    #[test]
    fn signature_equality_is_exact() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(!constant_time_eq(b"abcd", b"abc"));
    }

    #[test]
    fn foreign_or_tampered_cursor_fails_uniformly() {
        let token = issue_cursor(SECRET, SRC, REF, 41);
        // Minted for another account's source, or another ref.
        assert_eq!(
            parse_cursor(SECRET, OTHER_SRC, REF, &token),
            Err(OpStoreError::InvalidJournalCursor)
        );
        assert_eq!(
            parse_cursor(SECRET, SRC, "refs/heads/other", &token),
            Err(OpStoreError::InvalidJournalCursor)
        );
        // Sequence rewritten under the original signature.
        let tampered = token.replacen(".41.", ".42.", 1);
        assert_eq!(
            parse_cursor(SECRET, SRC, REF, &tampered),
            Err(OpStoreError::InvalidJournalCursor)
        );
        // Signature rewritten under the original sequence.
        let forged = format!("v1.41.{}", "0".repeat(64));
        assert_eq!(
            parse_cursor(SECRET, SRC, REF, &forged),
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
                parse_cursor(SECRET, SRC, REF, token),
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
