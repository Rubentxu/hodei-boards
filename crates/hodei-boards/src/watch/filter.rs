//! Incremental wake filter (HDB-178): the pure selection of fresh
//! visible events and the gap decision, with no delivery state.

use std::collections::HashSet;

use super::subscription::WakeAccess;
use super::WakeEvent;

/// Fresh events selected for one fetch, with the duplicate count.
pub(super) struct FreshSelection {
    pub(super) ready: Vec<WakeEvent>,
    pub(super) duplicates_skipped: usize,
}

/// Gap window for `cursor` against the retained window: the first
/// sequence that would continue the cursor and the first sequence
/// still retained, when the window jumped past the cursor.
pub(super) fn gap_window(cursor: u64, earliest_available: u64) -> Option<(u64, u64)> {
    let expected_next = cursor.saturating_add(1);
    if cursor > 0 && earliest_available > expected_next {
        return Some((expected_next, earliest_available));
    }
    None
}

/// Selects the events `actor` may execute next from `events`:
/// events at or below `cursor` count as duplicates, already
/// executed operations and tasks the actor cannot read are
/// skipped, and the rest come back in sequence order.
pub(super) fn select_fresh(
    events: &[WakeEvent],
    cursor: u64,
    executed_operations: &HashSet<String>,
    actor: &str,
    access: &WakeAccess,
) -> FreshSelection {
    let mut duplicates_skipped = 0usize;
    let mut ready = Vec::new();
    for event in events {
        if event.sequence <= cursor {
            duplicates_skipped += 1;
            continue;
        }
        if executed_operations.contains(&event.operation_id) {
            continue;
        }
        if !access.can_read(actor, event.kind.task_id()) {
            continue;
        }
        ready.push(event.clone());
    }
    FreshSelection {
        ready,
        duplicates_skipped,
    }
}
