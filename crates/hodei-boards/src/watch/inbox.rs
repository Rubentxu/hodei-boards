//! Personal inbox projection (HDB-403): one entry per wake alert
//! the actor may read, with read state kept apart from resolved
//! state and every view revalidated against the current grants.
//!
//! The inbox is a pure projection over [`super::WakeEvent`]s: it
//! invents no alerts of its own. Ingestion deduplicates by
//! operation identity (an alert delivered twice keeps one entry),
//! opening an entry returns the existing local API context route
//! of its task after rechecking [`super::WakeAccess`], and
//! revoking access removes the entry from every view and counter
//! without deleting the stored projection.

use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::subscription::WakeAccess;
use super::{WakeEvent, WakeKind, WakePoll, MAX_WAKE_OPERATION_LEN};

/// Inbox category of one wake kind: what the alert asks of the
/// person (answer a question, review, recover a reservation,
/// notice a cleared block) or a plain reservation change.
fn category_of(kind: &WakeKind) -> &'static str {
    match kind {
        WakeKind::QuestionPending { .. } => "question",
        WakeKind::ReviewPending { .. } => "review",
        WakeKind::DependencyResolved { .. } => "unblocked",
        WakeKind::ReservationChanged { state, .. } if state == "quarantined" => "recovery",
        WakeKind::ReservationChanged { .. } => "reservation",
    }
}

/// Existing local API context route of `task_id`, with the id
/// percent-encoded so any task id stays one path segment.
fn context_ref(task_id: &str) -> String {
    let mut encoded = String::with_capacity(task_id.len());
    for byte in task_id.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    format!("/api/tasks/{encoded}/context")
}

/// One alert in a [`PersonalInbox`].
///
/// `read` and `resolved` are independent flags: reading an alert
/// (for example by opening it) never resolves the work behind it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxEntry {
    /// Stable operation identity (the deduplication key).
    pub operation_id: String,
    /// Log sequence the alert arrived with.
    pub sequence: u64,
    /// Wake kind and payload behind the alert.
    pub kind: WakeKind,
    /// Plain motive of the transition.
    pub reason: String,
    /// The person has seen this alert.
    pub read: bool,
    /// The work behind the alert is done.
    pub resolved: bool,
}

impl InboxEntry {
    /// Task this alert concerns.
    #[must_use]
    pub fn task_id(&self) -> &str {
        self.kind.task_id()
    }

    /// Inbox category of this alert.
    #[must_use]
    pub fn category(&self) -> &'static str {
        category_of(&self.kind)
    }

    /// Whether the work behind the alert is still open.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        !self.resolved
    }

    /// JSON document one inbox consumer receives for this entry.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "operationId": self.operation_id,
            "sequence": self.sequence,
            "kind": self.kind.as_str(),
            "category": self.category(),
            "taskId": self.task_id(),
            "reason": self.reason,
            "read": self.read,
            "resolved": self.resolved,
            "contextRef": context_ref(self.task_id()),
        })
    }
}

/// Where opening an entry leads: the verified context of its
/// task, reached only after permission revalidation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboxContext {
    /// Operation identity of the opened entry.
    pub operation_id: String,
    /// Task the entry concerns.
    pub task_id: String,
    /// Inbox category of the entry.
    pub category: &'static str,
    /// Local API context route of the task.
    pub context_ref: String,
    /// Entry is read after opening.
    pub read: bool,
    /// Entry resolved state (opening never resolves).
    pub resolved: bool,
}

/// Visible counters of one inbox under the grants of one moment:
/// revoked tasks contribute nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InboxCounters {
    /// Entries the actor may read now.
    pub visible: usize,
    /// Visible entries not yet read.
    pub unread: usize,
    /// Visible entries whose work is still open.
    pub unresolved: usize,
    /// Open visible entries per category.
    pub by_category: BTreeMap<String, usize>,
}

impl InboxCounters {
    /// JSON document of these counters.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "visible": self.visible,
            "unread": self.unread,
            "unresolved": self.unresolved,
            "byCategory": self.by_category,
        })
    }
}

/// Personal inbox of one actor over the wake events it may read.
///
/// Entries are stored by operation identity and only ever shown
/// through the current [`WakeAccess`] grants: views and counters
/// take the access registry on every call, so a revocation takes
/// effect on the very next view. Stored entries are not deleted
/// on revocation; a later re-grant makes them visible again.
#[derive(Debug, Default)]
pub struct PersonalInbox {
    actor: String,
    entries: BTreeMap<String, InboxEntry>,
}

impl PersonalInbox {
    /// Creates an empty inbox for `actor`.
    #[must_use]
    pub fn new(actor: impl Into<String>) -> Self {
        Self {
            actor: actor.into(),
            entries: BTreeMap::new(),
        }
    }

    /// Actor this inbox belongs to.
    #[must_use]
    pub fn actor(&self) -> &str {
        &self.actor
    }

    fn visible<'a>(&self, entry: &'a InboxEntry, access: &WakeAccess) -> Option<&'a InboxEntry> {
        access
            .can_read(&self.actor, entry.task_id())
            .then_some(entry)
    }

    /// Ingests one alert. Returns `true` when a new entry was
    /// stored; a duplicate operation identity keeps the single
    /// existing entry (and its read/resolved state) and returns
    /// `false`, as does an alert whose task the actor cannot
    /// read right now or whose identity is empty or overlong.
    pub fn ingest(&mut self, event: &WakeEvent, access: &WakeAccess) -> bool {
        if event.operation_id.is_empty()
            || event.operation_id.len() > MAX_WAKE_OPERATION_LEN
            || !access.can_read(&self.actor, event.kind.task_id())
            || self.entries.contains_key(&event.operation_id)
        {
            return false;
        }
        self.entries.insert(
            event.operation_id.clone(),
            InboxEntry {
                operation_id: event.operation_id.clone(),
                sequence: event.sequence,
                kind: event.kind.clone(),
                reason: event.reason.clone(),
                read: false,
                resolved: false,
            },
        );
        true
    }

    /// Ingests every event of one poll outcome and returns how
    /// many new entries were stored. Non-ready outcomes carry no
    /// events, so a gap or a revocation ingests nothing.
    pub fn ingest_poll(&mut self, poll: &WakePoll, access: &WakeAccess) -> usize {
        poll.events()
            .iter()
            .filter(|event| self.ingest(event, access))
            .count()
    }

    /// Visible entries in sequence order (operation identity
    /// breaks sequence ties). Revoked tasks never appear.
    #[must_use]
    pub fn entries(&self, access: &WakeAccess) -> Vec<&InboxEntry> {
        let mut visible: Vec<&InboxEntry> = self
            .entries
            .values()
            .filter_map(|entry| self.visible(entry, access))
            .collect();
        visible.sort_by(|left, right| {
            left.sequence
                .cmp(&right.sequence)
                .then_with(|| left.operation_id.cmp(&right.operation_id))
        });
        visible
    }

    /// One visible entry by operation identity.
    #[must_use]
    pub fn get(&self, operation_id: &str, access: &WakeAccess) -> Option<&InboxEntry> {
        self.entries
            .get(operation_id)
            .and_then(|entry| self.visible(entry, access))
    }

    /// Marks one visible entry read. Reading never resolves the
    /// work behind the alert. Returns `false` when the entry is
    /// absent or not visible under the current grants.
    pub fn mark_read(&mut self, operation_id: &str, access: &WakeAccess) -> bool {
        let Some(entry) = self.entries.get_mut(operation_id) else {
            return false;
        };
        if !access.can_read(&self.actor, entry.task_id()) {
            return false;
        }
        entry.read = true;
        true
    }

    /// Marks the work behind one visible entry resolved (and
    /// read). Returns `false` when the entry is absent or not
    /// visible under the current grants.
    pub fn resolve(&mut self, operation_id: &str, access: &WakeAccess) -> bool {
        let Some(entry) = self.entries.get_mut(operation_id) else {
            return false;
        };
        if !access.can_read(&self.actor, entry.task_id()) {
            return false;
        }
        entry.read = true;
        entry.resolved = true;
        true
    }

    /// Opens one entry: revalidates permission against the
    /// current grants, marks the entry read (never resolved) and
    /// returns the context it links to. An absent or revoked
    /// entry yields `None` and exposes no payload.
    pub fn open(&mut self, operation_id: &str, access: &WakeAccess) -> Option<InboxContext> {
        let entry = self.entries.get_mut(operation_id)?;
        if !access.can_read(&self.actor, entry.task_id()) {
            return None;
        }
        entry.read = true;
        Some(InboxContext {
            operation_id: entry.operation_id.clone(),
            task_id: entry.task_id().to_string(),
            category: entry.category(),
            context_ref: context_ref(entry.task_id()),
            read: entry.read,
            resolved: entry.resolved,
        })
    }

    /// Counters over the entries visible under the current
    /// grants; revoked tasks contribute to no counter.
    #[must_use]
    pub fn counters(&self, access: &WakeAccess) -> InboxCounters {
        let mut counters = InboxCounters::default();
        for entry in self.entries(access) {
            counters.visible += 1;
            if !entry.read {
                counters.unread += 1;
            }
            if entry.is_open() {
                counters.unresolved += 1;
                *counters
                    .by_category
                    .entry(entry.category().to_string())
                    .or_insert(0) += 1;
            }
        }
        counters
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(id: &str, sequence: u64, kind: WakeKind) -> WakeEvent {
        WakeEvent {
            sequence,
            operation_id: id.to_string(),
            kind,
            reason: "test".to_string(),
            suggestion_does_not_reserve: true,
        }
    }

    fn question(task_id: &str) -> WakeKind {
        WakeKind::QuestionPending {
            task_id: task_id.to_string(),
            question_index: 0,
        }
    }

    fn access_for(actor: &str, tasks: &[&str]) -> WakeAccess {
        let access = WakeAccess::new();
        assert!(access.grant(actor, tasks.iter().copied()));
        access
    }

    #[test]
    fn duplicate_delivery_keeps_one_entry() {
        let access = access_for("ana", &["HDB-1"]);
        let mut inbox = PersonalInbox::new("ana");
        let alert = event("op-1", 1, question("HDB-1"));
        assert!(inbox.ingest(&alert, &access));
        assert!(!inbox.ingest(&alert, &access));
        assert_eq!(
            inbox.ingest_poll(&WakePoll::Ready(vec![alert]), &access),
            0,
            "a replayed poll must not add a second entry"
        );
        assert_eq!(inbox.entries(&access).len(), 1);
        let counters = inbox.counters(&access);
        assert_eq!(counters.visible, 1);
        assert_eq!(counters.by_category["question"], 1);
    }

    #[test]
    fn reading_does_not_resolve() {
        let access = access_for("ana", &["HDB-1"]);
        let mut inbox = PersonalInbox::new("ana");
        assert!(inbox.ingest(&event("op-1", 1, question("HDB-1")), &access));
        assert!(inbox.mark_read("op-1", &access));
        let entry = inbox.get("op-1", &access).expect("entry");
        assert!(entry.read);
        assert!(!entry.resolved);
        assert!(entry.is_open());
        let counters = inbox.counters(&access);
        assert_eq!(counters.unread, 0);
        assert_eq!(counters.unresolved, 1);
        assert!(inbox.resolve("op-1", &access));
        let entry = inbox.get("op-1", &access).expect("entry");
        assert!(entry.resolved);
        assert_eq!(inbox.counters(&access).unresolved, 0);
    }

    #[test]
    fn open_links_to_context_and_revalidates() {
        let access = access_for("ana", &["HDB-1"]);
        let mut inbox = PersonalInbox::new("ana");
        assert!(inbox.ingest(&event("op-1", 1, question("HDB-1")), &access));
        let context = inbox.open("op-1", &access).expect("visible entry opens");
        assert_eq!(context.task_id, "HDB-1");
        assert_eq!(context.context_ref, "/api/tasks/HDB-1/context");
        assert!(context.read);
        assert!(!context.resolved, "opening must not resolve");
        access.revoke_task("ana", "HDB-1");
        assert!(inbox.open("op-1", &access).is_none());
        assert!(inbox.get("op-1", &access).is_none());
        assert!(inbox.entries(&access).is_empty());
        assert_eq!(inbox.counters(&access).visible, 0);
    }

    #[test]
    fn revocation_removes_cards_and_counters_only_for_that_task() {
        let access = access_for("ana", &["HDB-1", "HDB-2"]);
        let mut inbox = PersonalInbox::new("ana");
        assert!(inbox.ingest(&event("op-1", 1, question("HDB-1")), &access));
        assert!(inbox.ingest(
            &event(
                "op-2",
                2,
                WakeKind::ReviewPending {
                    task_id: "HDB-2".to_string(),
                    status: "In Review".to_string(),
                },
            ),
            &access
        ));
        assert_eq!(inbox.counters(&access).visible, 2);
        access.revoke_task("ana", "HDB-1");
        let counters = inbox.counters(&access);
        assert_eq!(counters.visible, 1);
        assert_eq!(counters.unresolved, 1);
        assert_eq!(counters.by_category.get("question"), None);
        assert_eq!(counters.by_category["review"], 1);
        access.revoke_actor("ana");
        assert_eq!(inbox.counters(&access).visible, 0);
        assert!(inbox.entries(&access).is_empty());
    }

    #[test]
    fn ingest_refuses_unreadable_task() {
        let access = access_for("ana", &["HDB-1"]);
        let mut inbox = PersonalInbox::new("ana");
        assert!(!inbox.ingest(&event("op-9", 1, question("HDB-9")), &access));
        assert!(inbox.entries(&access).is_empty());
    }

    #[test]
    fn categories_cover_the_wake_kinds() {
        let access = access_for("ana", &["HDB-1"]);
        let mut inbox = PersonalInbox::new("ana");
        for (id, kind, category) in [
            ("op-q", question("HDB-1"), "question"),
            (
                "op-r",
                WakeKind::ReviewPending {
                    task_id: "HDB-1".to_string(),
                    status: "In Review".to_string(),
                },
                "review",
            ),
            (
                "op-u",
                WakeKind::DependencyResolved {
                    task_id: "HDB-1".to_string(),
                    resolved_dependencies: vec!["HDB-0".to_string()],
                },
                "unblocked",
            ),
            (
                "op-c",
                WakeKind::ReservationChanged {
                    task_id: "HDB-1".to_string(),
                    state: "quarantined".to_string(),
                    holder_subject: None,
                    generation: None,
                    lease_expires_at_unix: None,
                },
                "recovery",
            ),
        ] {
            assert!(inbox.ingest(&event(id, 1, kind), &access), "{id}");
            assert_eq!(inbox.get(id, &access).expect("entry").category(), category);
        }
    }

    #[test]
    fn context_ref_encodes_task_id_as_one_segment() {
        assert_eq!(context_ref("HDB-1"), "/api/tasks/HDB-1/context");
        assert_eq!(context_ref("TASK 1/x"), "/api/tasks/TASK%201%2Fx/context");
    }
}
