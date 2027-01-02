//! Sequenced wake cursor authority (HDB-178): the append-only log
//! whose sequences consumers resume from.

use super::{WakeDraft, WakeEvent};

/// Append-only sequenced wake stream with a retained window.
///
/// Sequences start at 1 and increase by one per event, exactly like
/// the DAE1 remote stream: a consumer cursor is the last sequence it
/// consumed, events at or below it are duplicates, and when the
/// retained window jumps past a cursor the consumer sees an explicit
/// gap instead of silently resuming mid-stream.
#[derive(Debug, Clone)]
pub struct WakeLog {
    events: Vec<WakeEvent>,
    earliest_retained: u64,
    next_sequence: u64,
}

impl WakeLog {
    /// Creates an empty log (latest sequence 0, nothing retained).
    #[must_use]
    pub fn new() -> Self {
        Self {
            events: Vec::new(),
            earliest_retained: 0,
            next_sequence: 1,
        }
    }

    /// Sequences and stores one draft, returning the stored event.
    pub fn append(&mut self, draft: WakeDraft) -> WakeEvent {
        let event = WakeEvent {
            sequence: self.next_sequence,
            operation_id: draft.operation_id,
            kind: draft.kind,
            reason: draft.reason,
            suggestion_does_not_reserve: true,
        };
        self.next_sequence = self.next_sequence.saturating_add(1);
        if self.earliest_retained == 0 {
            self.earliest_retained = event.sequence;
        }
        self.events.push(event.clone());
        event
    }

    /// Sequences and stores every draft, in order.
    pub fn append_all(&mut self, drafts: Vec<WakeDraft>) -> Vec<WakeEvent> {
        drafts.into_iter().map(|draft| self.append(draft)).collect()
    }

    /// Last assigned sequence (0 before the first event).
    #[must_use]
    pub fn latest_sequence(&self) -> u64 {
        self.next_sequence.saturating_sub(1)
    }

    /// Next sequence [`Self::append`] will assign.
    #[must_use]
    pub(crate) fn next_sequence(&self) -> u64 {
        self.next_sequence
    }

    /// First sequence still retained (0 when nothing was appended).
    #[must_use]
    pub fn earliest_available(&self) -> u64 {
        self.earliest_retained
    }

    /// Events currently retained, in sequence order.
    #[must_use]
    pub fn events(&self) -> &[WakeEvent] {
        &self.events
    }

    /// Number of retained events.
    #[must_use]
    pub fn len(&self) -> usize {
        self.events.len()
    }

    /// Whether no event is retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Drops every retained event below `sequence`, as a lagging
    /// source window does. Sequences are never reused afterwards.
    pub fn retain_from(&mut self, sequence: u64) {
        if sequence <= self.earliest_retained {
            return;
        }
        self.events.retain(|event| event.sequence >= sequence);
        self.earliest_retained = if self.events.is_empty() {
            sequence
        } else {
            self.events[0].sequence
        };
    }

    /// Rebuilds a log from persisted parts (HDB-369): the retained
    /// events in sequence order, the first retained sequence and
    /// the next sequence to assign. Restored logs continue the
    /// original numbering, so a consumer cursor taken before a
    /// restart keeps its meaning afterwards.
    pub(crate) fn restore(
        events: Vec<WakeEvent>,
        earliest_retained: u64,
        next_sequence: u64,
    ) -> Self {
        Self {
            events,
            earliest_retained,
            next_sequence,
        }
    }

    /// Retained events strictly after `after_sequence`, in order:
    /// the missed events a reconnecting consumer recovers.
    #[must_use]
    pub fn missed_after(&self, after_sequence: u64) -> Vec<WakeEvent> {
        self.events
            .iter()
            .filter(|event| event.sequence > after_sequence)
            .cloned()
            .collect()
    }
}
