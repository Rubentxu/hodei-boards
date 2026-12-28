//! Wake delivery outcome and execution (HDB-178): handlers run
//! once per operation identity, never twice.

use std::collections::HashSet;

use super::WakeEvent;

/// Maximum accepted length of one wake operation identity.
pub const MAX_WAKE_OPERATION_LEN: usize = 1024;

/// Outcome of one `WakeConsumer::fetch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakePoll {
    /// Fresh visible events ready to execute, in sequence order.
    Ready(Vec<WakeEvent>),
    /// Nothing fresh for this actor: every retained event was
    /// already consumed, executed, or invisible to the actor.
    UpToDate {
        /// Cursor sequence the fetch compared against the log.
        cursor_sequence: u64,
        /// Events at or below the cursor skipped as duplicates.
        duplicates_skipped: usize,
    },
    /// The retained window jumped past the consumer cursor (a
    /// lagging source). No payload is delivered and coverage is
    /// declared incomplete; the consumer must rebuild or reset its
    /// cursor before resuming.
    Gap {
        /// First sequence that would continue the cursor.
        expected_next: u64,
        /// First sequence the log still retains.
        earliest_available: u64,
    },
    /// The actor is no longer registered: delivery is interrupted
    /// and no payload was handed out.
    Revoked {
        /// Actor whose access was revoked.
        actor: String,
    },
}

impl WakePoll {
    /// Whether this outcome certifies complete coverage. Only a gap
    /// leaves coverage incomplete; a lagging source never reports
    /// itself up to date.
    #[must_use]
    pub const fn coverage_complete(&self) -> bool {
        !matches!(self, Self::Gap { .. })
    }

    /// Events to execute (empty unless `Ready`).
    #[must_use]
    pub fn events(&self) -> &[WakeEvent] {
        match self {
            Self::Ready(events) => events,
            Self::UpToDate { .. } | Self::Gap { .. } | Self::Revoked { .. } => &[],
        }
    }
}

/// Executes `handler` once per not-yet-executed operation in
/// `events`, in order, recording each executed identity in
/// `executed_operations` and returning how many ran.
pub(super) fn execute_pending(
    events: &[WakeEvent],
    executed_operations: &mut HashSet<String>,
    handler: &mut dyn FnMut(&WakeEvent),
) -> usize {
    let mut executed = 0usize;
    for event in events {
        if event.operation_id.is_empty()
            || event.operation_id.len() > MAX_WAKE_OPERATION_LEN
            || executed_operations.contains(&event.operation_id)
        {
            continue;
        }
        handler(event);
        executed_operations.insert(event.operation_id.clone());
        executed += 1;
    }
    executed
}
