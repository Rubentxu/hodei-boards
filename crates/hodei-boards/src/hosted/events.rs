//! Hosted event log, binding cursors and subscriptions. Split
//! verbatim from `hosted.rs` (HDB-157); the only seam change is
//! `scope.source_hrn` read through its public accessor, because
//! the field is private to the authorization module.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_authz::VerifiedContext;
use hodei_boards_backlog::locks::sha256_hex;
use hodei_hrn::Hrn;

use super::authorization::{HostedAuthorizer, HostedError, TrustedScope};

/// Generates a per-process cursor secret. Cursors are not portable
/// across restarts: a reconnect after restart must resync without a
/// cursor, which is fail-closed by construction.
#[must_use]
pub fn generate_cursor_secret() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    sha256_hex(format!("{nanos}:{}:{sequence}", std::process::id()).as_bytes())
}

fn cursor_signature(
    secret: &str,
    principal_subject: &str,
    account: &str,
    bundle_revision: &str,
    seq: u64,
) -> String {
    sha256_hex(format!("{secret}|{principal_subject}|{account}|{bundle_revision}|{seq}").as_bytes())
}

/// Issues an opaque cursor bound to principal, account, effective
/// bundle revision and sequence. The token itself reveals none of
/// them beyond the sequence marker needed for replay bookkeeping.
#[must_use]
pub fn issue_cursor(
    secret: &str,
    context: &VerifiedContext,
    bundle_revision: &str,
    seq: u64,
) -> String {
    let principal = context.principal().subject().as_str();
    let account = context.account().as_str();
    let revision_mark = sha256_hex(bundle_revision.as_bytes())[..16].to_string();
    let signature = cursor_signature(secret, principal, account, bundle_revision, seq);
    format!("v1.{seq}.{revision_mark}.{signature}")
}

/// Validates a cursor for this principal under the *current* effective
/// revision. A cursor minted under an older revision returns
/// [`HostedError::StaleRevision`], never a replay (AC3).
pub fn validate_cursor(
    secret: &str,
    context: &VerifiedContext,
    bundle_revision: &str,
    token: &str,
) -> Result<u64, HostedError> {
    let mut parts = token.split('.');
    let (version, seq_raw, revision_mark, signature) =
        (parts.next(), parts.next(), parts.next(), parts.next());
    if version != Some("v1") || parts.next().is_some() {
        return Err(HostedError::InvalidCursor);
    }
    let (Some(seq_raw), Some(revision_mark), Some(signature)) = (seq_raw, revision_mark, signature)
    else {
        return Err(HostedError::InvalidCursor);
    };
    let seq: u64 = seq_raw.parse().map_err(|_| HostedError::InvalidCursor)?;
    let expected_mark = sha256_hex(bundle_revision.as_bytes())[..16].to_string();
    if revision_mark != expected_mark {
        return Err(HostedError::StaleRevision);
    }
    let expected = cursor_signature(
        secret,
        context.principal().subject().as_str(),
        context.account().as_str(),
        bundle_revision,
        seq,
    );
    if signature != expected {
        return Err(HostedError::InvalidCursor);
    }
    Ok(seq)
}

/// One hosted event. Task events carry the task identifier inside the
/// trusted source; replay re-authorizes every event before delivery.
/// Every event is scoped to the source that produced it: a replay
/// under another account or source never receives it, even when the
/// task identifier is identical in both sources.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedEvent {
    /// Monotonic sequence inside the event log.
    pub seq: u64,
    /// Event kind, for example `task-updated` or `source-changed`.
    pub kind: String,
    /// Task identifier for task events, otherwise `None`.
    pub task_id: Option<String>,
    /// Trusted source that produced the event.
    pub source_hrn: Hrn,
}

/// Default retained-event bound of the hosted event log
/// (HDB-307). Older events are pruned on append; `base_seq`
/// never moves backwards and sequence numbers are never reused.
pub const EVENT_LOG_MAX_RETAINED: usize = 10_000;

#[derive(Debug)]
struct EventLogInner {
    events: VecDeque<HostedEvent>,
    /// Sequence of the most recently pruned event (0 when nothing
    /// was pruned). Retained events start at `base_seq + 1`.
    base_seq: u64,
    max_retained: usize,
}

impl Default for EventLogInner {
    fn default() -> Self {
        Self {
            events: VecDeque::new(),
            base_seq: 0,
            max_retained: EVENT_LOG_MAX_RETAINED,
        }
    }
}

/// Append-only in-process event log for the hosted profile.
///
/// Bounded (HDB-307): at most `max_retained` events are kept.
/// Pruning advances `base_seq`; total [`EventLog::len`] and
/// issued sequences never move. A replay cursor behind
/// `base_seq` has missed pruned events and fails with
/// [`HostedError::CursorExpired`] — the documented semantics is
/// fail-closed resync without a cursor, never a silent partial
/// replay. A replay without a cursor returns the retained
/// window (full-resync semantics).
#[derive(Debug, Default)]
pub struct EventLog {
    inner: Mutex<EventLogInner>,
}

impl EventLog {
    /// Builds an empty log with the default retained bound.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds an empty log retaining at most `max_retained`
    /// events (HDB-307; clamped to at least one).
    #[must_use]
    pub fn with_max_retained(max_retained: usize) -> Self {
        Self {
            inner: Mutex::new(EventLogInner {
                max_retained: max_retained.max(1),
                ..EventLogInner::default()
            }),
        }
    }

    /// Appends an event scoped to `source_hrn` and returns its
    /// sequence. Prunes the oldest events beyond the retained bound
    /// (HDB-307). The source scope is mandatory: an unscoped append
    /// could later be replayed to a different account whose source
    /// happens to carry the same task identifier.
    pub fn append(&self, source_hrn: Hrn, kind: impl Into<String>, task_id: Option<String>) -> u64 {
        let mut inner = self.inner.lock().expect("event log lock");
        let seq = inner.base_seq + inner.events.len() as u64 + 1;
        inner.events.push_back(HostedEvent {
            seq,
            kind: kind.into(),
            task_id,
            source_hrn,
        });
        while inner.events.len() > inner.max_retained {
            inner.events.pop_front();
            inner.base_seq += 1;
        }
        seq
    }

    /// Total number of events appended so far, pruned included.
    /// This is the cursor head: issued cursors name this value.
    #[must_use]
    pub fn len(&self) -> u64 {
        let inner = self.inner.lock().expect("event log lock");
        inner.base_seq + inner.events.len() as u64
    }

    /// Whether the log is empty (nothing ever appended).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Events currently retained (HDB-307).
    #[must_use]
    pub fn retained_len(&self) -> usize {
        self.inner.lock().expect("event log lock").events.len()
    }

    /// Sequence of the most recently pruned event, 0 when
    /// nothing was pruned (HDB-307).
    #[must_use]
    pub fn base_seq(&self) -> u64 {
        self.inner.lock().expect("event log lock").base_seq
    }

    /// Atomic replay snapshot (HDB-307 F1): the expiry check, the
    /// retained-range copy and the head sequence are taken under a
    /// single lock guard, so a concurrent append (which may prune)
    /// can never slip between them. Returns the events after `after`
    /// plus the head the next cursor must name: on `Ok` the range is
    /// contiguous and ends exactly at that head, or the replay fails
    /// with [`HostedError::CursorExpired`] when a cursor (`has_cursor`)
    /// sits behind `base_seq`. A cursor-less snapshot never expires.
    fn snapshot_after(
        &self,
        after: u64,
        has_cursor: bool,
    ) -> Result<(Vec<HostedEvent>, u64), HostedError> {
        let inner = self.inner.lock().expect("event log lock");
        if has_cursor && after < inner.base_seq {
            return Err(HostedError::CursorExpired);
        }
        let events: Vec<HostedEvent> = inner
            .events
            .iter()
            .filter(|event| event.seq > after)
            .cloned()
            .collect();
        let head = inner.base_seq + inner.events.len() as u64;
        Ok((events, head))
    }
}

/// Replays events after the cursor, keeping only events this
/// principal may currently read under the current effective revision.
/// Withheld task events are skipped silently (AC1/AC3).
///
/// The expiry check, the event snapshot and the head named by the
/// next cursor come from one atomic [`EventLog`] snapshot (HDB-307
/// F1): a cursor behind the retained window fails closed with
/// [`HostedError::CursorExpired`] (resync without a cursor), and a
/// cursor-less replay returns the retained window. Authorization
/// filtering runs over the already-consistent snapshot, so it can
/// drop visible events but never move the issued head.
pub fn replay_events(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    log: &EventLog,
    secret: &str,
    cursor: Option<&str>,
) -> Result<(Vec<HostedEvent>, String), HostedError> {
    let revision = authorizer.revision();
    let after = match cursor {
        Some(token) => validate_cursor(secret, context, &revision, token)?,
        None => 0,
    };
    let (snapshot, head) = log.snapshot_after(after, cursor.is_some())?;
    let visible: Vec<HostedEvent> = snapshot
        .into_iter()
        .filter(|event| {
            event.source_hrn == *scope.source_hrn()
                && match &event.task_id {
                    Some(task_id) => authorizer.can_read_task(context, scope, task_id),
                    None => authorizer.can_read_source(context, scope),
                }
        })
        .collect();
    let next = issue_cursor(secret, context, &revision, head);
    Ok((visible, next))
}

/// An active subscription bound to principal, account and the
/// effective revision at subscribe time. Revalidation compares the
/// live revision and re-decides source access; a mismatch cuts the
/// subscription instead of trusting the earlier decision (AC3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedSubscription {
    principal_subject: String,
    account: String,
    bundle_revision: String,
    source_hrn: Hrn,
}

impl HostedSubscription {
    /// Binds a new subscription to the current effective revision.
    #[must_use]
    pub fn new(
        authorizer: &HostedAuthorizer,
        context: &VerifiedContext,
        scope: &TrustedScope,
    ) -> Self {
        Self {
            principal_subject: context.principal().subject().as_str().to_string(),
            account: context.account().as_str().to_string(),
            bundle_revision: authorizer.revision(),
            source_hrn: scope.source_hrn().clone(),
        }
    }

    /// Bundle revision this subscription was bound to.
    #[must_use]
    pub fn bundle_revision(&self) -> &str {
        &self.bundle_revision
    }

    /// Whether the subscription may still receive events now.
    #[must_use]
    pub fn allows(
        &self,
        authorizer: &HostedAuthorizer,
        context: &VerifiedContext,
        scope: &TrustedScope,
    ) -> bool {
        self.principal_subject == context.principal().subject().as_str()
            && self.account == context.account().as_str()
            && self.source_hrn == *scope.source_hrn()
            && self.bundle_revision == authorizer.revision()
            && authorizer.can_read_source(context, scope)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_source() -> Hrn {
        Hrn::new(
            "hodei",
            "boards",
            "global",
            "acme",
            "BacklogSource",
            "src-main",
        )
        .expect("test source hrn")
    }

    #[test]
    fn pruning_preserves_total_len_and_sequences() {
        // HDB-307 AC2: base_seq advances, len() stays the cursor
        // head, sequences are never reused, retained stays bounded.
        let log = EventLog::with_max_retained(3);
        let mut seqs = Vec::new();
        for _ in 0..10 {
            seqs.push(log.append(test_source(), "task-updated", None));
        }
        assert_eq!(seqs, (1..=10).collect::<Vec<_>>());
        assert_eq!(log.len(), 10);
        assert_eq!(log.retained_len(), 3);
        assert_eq!(log.base_seq(), 7);
        let (retained, _) = log.snapshot_after(0, false).expect("cursor-less snapshot");
        assert_eq!(
            retained.iter().map(|event| event.seq).collect::<Vec<_>>(),
            vec![8, 9, 10]
        );
        assert_eq!(log.append(test_source(), "task-updated", None), 11);
        assert_eq!(log.base_seq(), 8);
    }

    #[test]
    fn replay_snapshot_is_atomic_under_append_churn() {
        // HDB-307 F1: expiry check + snapshot + head under one
        // guard. While a writer appends (and prunes) continuously,
        // every cursor snapshot must either expire or return a
        // contiguous range starting at after+1 and ending exactly
        // at the returned head (no silent skip, no tail outside
        // the snapshot but inside the issued cursor); every
        // cursor-less snapshot must be contiguous and end at its
        // head. Limit: churn alone cannot prove a race impossible;
        // the single-guard construction is the proof and this test
        // pins the invariant under contention.
        use std::sync::Arc;
        let log = Arc::new(EventLog::with_max_retained(64));
        let writer = {
            let log = Arc::clone(&log);
            let source = test_source();
            std::thread::spawn(move || {
                for _ in 0..200_000 {
                    log.append(source.clone(), "task-updated", None);
                }
            })
        };
        let mut expired = 0usize;
        let mut snapshots = 0usize;
        for _ in 0..2_000 {
            match log.snapshot_after(1, true) {
                Ok((events, head)) => {
                    snapshots += 1;
                    if head > 1 {
                        assert_eq!(
                            events.first().map(|event| event.seq),
                            Some(2),
                            "cursor replay must not silently skip pruned events"
                        );
                        assert_eq!(
                            events.last().map(|event| event.seq),
                            Some(head),
                            "snapshot must end exactly at the issued head"
                        );
                        assert!(
                            events
                                .windows(2)
                                .all(|window| window[1].seq == window[0].seq + 1),
                            "cursor replay must be contiguous"
                        );
                    } else {
                        assert!(events.is_empty());
                    }
                }
                Err(HostedError::CursorExpired) => expired += 1,
                Err(other) => panic!("unexpected snapshot error: {other:?}"),
            }
            let (events, head) = log
                .snapshot_after(0, false)
                .expect("cursor-less snapshot never expires");
            if !events.is_empty() {
                assert_eq!(events.last().map(|event| event.seq), Some(head));
                assert!(events
                    .windows(2)
                    .all(|window| window[1].seq == window[0].seq + 1));
            }
        }
        writer.join().expect("writer thread");
        assert!(
            snapshots > 0 || expired > 0,
            "reader must have observed snapshots under churn"
        );
        // Deterministic tail: the fixed cursor is long pruned, the
        // retained window is contiguous and ends at the total head.
        assert_eq!(
            log.snapshot_after(1, true).err(),
            Some(HostedError::CursorExpired)
        );
        let (events, head) = log.snapshot_after(0, false).expect("cursor-less snapshot");
        assert_eq!(head, 200_000);
        assert_eq!(events.len(), 64);
        assert_eq!(events.first().map(|event| event.seq), Some(200_000 - 63));
        assert_eq!(events.last().map(|event| event.seq), Some(200_000));
        assert!(events
            .windows(2)
            .all(|window| window[1].seq == window[0].seq + 1));
    }

    #[test]
    fn default_bound_holds_under_massive_appends() {
        let log = EventLog::new();
        for _ in 0..(EVENT_LOG_MAX_RETAINED * 2) {
            log.append(test_source(), "task-updated", None);
        }
        assert_eq!(log.retained_len(), EVENT_LOG_MAX_RETAINED);
        assert_eq!(log.len(), (EVENT_LOG_MAX_RETAINED * 2) as u64);
        assert_eq!(log.base_seq(), EVENT_LOG_MAX_RETAINED as u64);
    }
}
