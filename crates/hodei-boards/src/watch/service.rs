//! Durable wake delivery service (HDB-369 / R12-WAKE).
//!
//! [`WakeService`] wires the library wake feed of HDB-101
//! ([`super::WakeFeed`], [`super::WakeLog`], [`super::WakeAccess`])
//! to the local surfaces: the `watch` CLI command (NDJSON), the
//! local API (one fetch, SSE and WebSocket) and the optional sync
//! daemon socket (`wake` operation). Every surface runs the same
//! cycle through [`poll_project`]: load the corpus, observe it,
//! persist what changed, then fetch one actor's events after a
//! cursor. The CLI works identically with the daemon stopped; the
//! daemon is a delivery accelerator over the same persisted feed
//! state, never an authority and never a new service.
//!
//! Wire model (NDJSON, one [`super::WakeEvent::to_json`] document
//! per line on the CLI, one JSON text frame or SSE `data:` per
//! event on the local API, one array element in the daemon
//! response): `sequence` (the resume cursor), `operationId`
//! (stable deduplication key), `kind` (`dependency-resolved`,
//! `question-pending`, `review-pending` or `reservation-changed`),
//! `taskId`, `reason` and `suggestionDoesNotReserve` (always
//! `true`: receiving a wake never reserves the task), plus the
//! kind-specific fields. The consumer cursor is the last sequence
//! it consumed; reconnecting from a cursor re-offers only newer
//! events, so a repeated fetch from the same cursor never
//! duplicates within a session and `operationId` dedupes
//! execution across replays. Two documented non-event documents
//! complete the model: a lagging consumer whose cursor fell
//! behind the retained window receives
//! `{"kind":"coverage-gap","expectedNext":N,"earliestAvailable":M,
//! "coverageComplete":false}` instead of payload, and a revoked
//! actor receives no payload at all. A live view never writes
//! tasks, drafts or claims: the only file this service writes is
//! its own feed state.
//!
//! Local visibility (the declared actor scope of the local
//! profile) is the My Work rule: a task is visible to an actor
//! when the actor is one of its assignees or currently holds its
//! reservation, both compared through
//! `hodei_boards_core::normalize_principal`. Grants are refreshed
//! from the corpus before every fetch and filtering happens in
//! [`super::WakeAccess`] before any payload is handed out, so an
//! actor without permission never receives another task's event.
//! Hosted surfaces fill grants from their authorizer instead and
//! do not use this local scope.
//!
//! Persistence: the feed log, the last observed snapshot and the
//! grant sets live in one JSON document at
//! `<backlog>/.work/wake-feed.json`, written atomically (temp
//! file plus rename). Reloading it after a process or daemon
//! restart continues the original sequence numbering, and
//! transitions are deduplicated by `operationId`, so a consumer
//! resuming by cursor recovers exactly the events it missed.
//! A corrupt state file is an error, never a silent reset.
//! Writes are last-writer-wins across concurrent processes: run
//! one delivery surface (CLI follow, daemon, or API streams) at
//! a time per project. A read-only project directory surfaces
//! the save error instead of pretending delivery is durable.
//!
//! Split note: this submodule is a descendant of `watch`, so it
//! may read the feed's private snapshot state for persistence;
//! the public facade in `watch.rs` stays the only path other
//! modules use.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::Task;
use serde_json::{json, Value};

use super::{
    reservation_snapshot, review_statuses_from_config, ReservationSnapshot, WakeAccess, WakeDraft,
    WakeEvent, WakeFeed, WakeLog, WakePoll, WakeConsumer,
};

/// Maximum retained wake events before the oldest window is
/// dropped (and lagging consumers start seeing coverage gaps).
pub const MAX_RETAINED_WAKE_EVENTS: u64 = 4096;

/// Feed state file name below `<backlog>/.work/`.
const WAKE_FEED_FILE: &str = "wake-feed.json";

/// Current persisted feed state version.
const WAKE_FEED_VERSION: u64 = 1;

/// Failures of the durable wake service.
#[derive(Debug)]
pub enum WakeServiceError {
    /// The feed state file could not be read or written.
    Io(String),
    /// The feed state file exists but is not a valid v1 document.
    Corrupt(String),
    /// The corpus, configuration or claim store could not be read.
    Backend(String),
}

impl std::fmt::Display for WakeServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) | Self::Corrupt(message) | Self::Backend(message) => {
                write!(formatter, "{message}")
            }
        }
    }
}

impl std::error::Error for WakeServiceError {}

/// One actor fetch over a project corpus: the poll outcome plus
/// the latest retained sequence (the cursor the fetch leaves the
/// consumer at, whether or not any event was visible to it).
#[derive(Debug)]
pub struct WakePollOutcome {
    /// Library fetch outcome for the actor after `cursor`.
    pub poll: WakePoll,
    /// Latest sequence assigned in the log (0 before any event).
    pub latest_sequence: u64,
}

/// Durable wake feed: corpus diffs in, per-actor events out.
#[derive(Debug)]
pub struct WakeService {
    feed: WakeFeed,
    log: WakeLog,
    access: WakeAccess,
    granted: HashMap<String, BTreeSet<String>>,
    observed: bool,
    dirty: bool,
}

impl WakeService {
    /// Creates an empty service waking on `review_statuses`.
    #[must_use]
    pub fn new(review_statuses: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            feed: WakeFeed::new(review_statuses),
            log: WakeLog::new(),
            access: WakeAccess::new(),
            granted: HashMap::new(),
            observed: false,
            dirty: false,
        }
    }

    /// State file of the feed serving `backlog_path`.
    #[must_use]
    pub fn path_for(backlog_path: &Path) -> PathBuf {
        backlog_path.join(".work").join(WAKE_FEED_FILE)
    }

    /// Loads the persisted feed at `path`, or creates an empty
    /// one (with `review_statuses`) when no state file exists.
    /// A present but unreadable or malformed file is an error:
    /// silently resetting it would renumber cursors consumers
    /// already hold.
    pub fn load_or_new(
        path: &Path,
        review_statuses: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<Self, WakeServiceError> {
        let content = match std::fs::read_to_string(path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::new(review_statuses));
            }
            Err(error) => {
                return Err(WakeServiceError::Io(format!(
                    "wake feed state cannot be read: {error}"
                )));
            }
        };
        let document: Value = serde_json::from_str(&content).map_err(|error| {
            WakeServiceError::Corrupt(format!("wake feed state is corrupt: {error}"))
        })?;
        Self::from_document(&document).ok_or_else(|| {
            WakeServiceError::Corrupt("wake feed state is corrupt: invalid v1 document".to_string())
        })
    }

    /// Whether unsaved changes (new events, trimmed window or a
    /// first observation) are pending.
    #[must_use]
    pub fn dirty(&self) -> bool {
        self.dirty
    }

    /// Latest assigned sequence (0 before any event).
    #[must_use]
    pub fn latest_sequence(&self) -> u64 {
        self.log.latest_sequence()
    }

    /// Replaces the grant set of every listed actor: tasks no
    /// longer visible are revoked before the next fetch, and an
    /// actor with an empty set stays registered (it receives
    /// nothing, it is not revoked).
    pub fn refresh_grants(&mut self, grants: &BTreeMap<String, BTreeSet<String>>) {
        for (actor, visible) in grants {
            let previous = self.granted.remove(actor).unwrap_or_default();
            for task_id in previous.difference(visible) {
                self.access.revoke_task(actor, task_id);
            }
            self.access
                .grant(actor, visible.iter().cloned().map(String::from));
            self.granted
                .insert(actor.clone(), visible.clone());
        }
    }

    /// Diffs one corpus snapshot into the log and returns the
    /// events this observation appended. Drafts whose
    /// `operationId` is already retained (a replay after restart)
    /// are skipped, so sequences are never reused or duplicated.
    /// Grants are the caller's job ([`Self::refresh_grants`])
    /// because visibility is a profile decision, not a feed one.
    pub fn observe(
        &mut self,
        tasks: &[Task],
        config: &BacklogConfig,
        reservation_of: &dyn Fn(&str) -> Option<ReservationSnapshot>,
    ) -> Vec<WakeEvent> {
        let first_observation = !self.observed;
        let drafts = self.feed.observe(tasks, config, reservation_of);
        self.observed = true;
        let known: HashSet<&str> = self
            .log
            .events()
            .iter()
            .map(|event| event.operation_id.as_str())
            .collect();
        let fresh: Vec<WakeDraft> = drafts
            .into_iter()
            .filter(|draft| !known.contains(draft.operation_id.as_str()))
            .collect();
        let appended = self.log.append_all(fresh);
        if !appended.is_empty() || self.apply_retention() || first_observation {
            self.dirty = true;
        }
        appended
    }

    /// Drops the oldest events past the retention cap.
    /// Returns whether anything was dropped.
    fn apply_retention(&mut self) -> bool {
        let latest = self.log.latest_sequence();
        if latest >= MAX_RETAINED_WAKE_EVENTS
            && self.log.len() as u64 > MAX_RETAINED_WAKE_EVENTS
        {
            self.log
                .retain_from(latest + 1 - MAX_RETAINED_WAKE_EVENTS);
            return true;
        }
        false
    }

    /// Fetches the events `actor` may execute after `cursor`.
    /// Filtering by identity happens inside the library consumer
    /// before any payload is returned.
    #[must_use]
    pub fn fetch(&self, actor: &str, cursor: u64) -> WakePoll {
        WakeConsumer::with_cursor(actor, self.access.clone(), cursor).fetch(&self.log)
    }

    /// Writes the feed state atomically (temp file plus rename
    /// in the same directory) and clears the dirty flag on
    /// success. A failed write leaves the flag set and reports
    /// the error, so delivery is never claimed durable when the
    /// state did not land.
    pub fn save(&mut self, path: &Path) -> Result<(), WakeServiceError> {
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(dir).map_err(|error| {
            WakeServiceError::Io(format!("wake feed state cannot be written: {error}"))
        })?;
        let counter = crate::task_claims::claim_now();
        let tmp = dir.join(format!(
            ".wake-feed.{}.{}-{counter}.tmp",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|delta| delta.as_nanos())
                .unwrap_or_default()
        ));
        let content = self.to_document().to_string();
        std::fs::write(&tmp, content).map_err(|error| {
            WakeServiceError::Io(format!("wake feed state cannot be written: {error}"))
        })?;
        std::fs::rename(&tmp, path).map_err(|error| {
            let _ = std::fs::remove_file(&tmp);
            WakeServiceError::Io(format!("wake feed state cannot be written: {error}"))
        })?;
        self.dirty = false;
        Ok(())
    }

    fn to_document(&self) -> Value {
        let previous: serde_json::Map<String, Value> = self
            .feed
            .previous
            .iter()
            .map(|(task_id, state)| {
                (
                    task_id.clone(),
                    json!({
                        "status": state.status,
                        "isBlocked": state.is_blocked,
                        "blockingDependencies": state.blocking_dependencies,
                        "missingDependencies": state.missing_dependencies,
                        "unansweredQuestions": state.unanswered_questions,
                        "reservation": state.reservation.as_ref().map(|snapshot| json!({
                            "state": snapshot.state,
                            "holderSubject": snapshot.holder_subject,
                            "generation": snapshot.generation,
                            "leaseExpiresAtUnix": snapshot.lease_expires_at_unix,
                        })),
                    }),
                )
            })
            .collect();
        let granted: serde_json::Map<String, Value> = self
            .granted
            .iter()
            .map(|(actor, visible)| (actor.clone(), json!(visible)))
            .collect();
        json!({
            "version": WAKE_FEED_VERSION,
            "observed": self.observed,
            "log": {
                "nextSequence": self.log.next_sequence(),
                "earliestRetained": self.log.earliest_available(),
                "events": self.log.events().iter().map(WakeEvent::to_json).collect::<Vec<_>>(),
            },
            "feed": {
                "reviewStatuses": self.feed.review_statuses.iter().collect::<Vec<_>>(),
                "previous": previous,
                "blockedEpochs": self.feed.blocked_epochs,
                "reviewEpochs": self.feed.review_epochs,
            },
            "granted": granted,
        })
    }

    fn from_document(document: &Value) -> Option<Self> {
        if document.get("version")?.as_u64()? != WAKE_FEED_VERSION {
            return None;
        }
        let log_document = document.get("log")?;
        let mut events = Vec::new();
        for entry in log_document.get("events")?.as_array()? {
            events.push(WakeEvent::from_json(entry)?);
        }
        let latest = events.last().map_or(0, |event| event.sequence);
        let next_sequence = log_document
            .get("nextSequence")
            .and_then(Value::as_u64)
            .filter(|next| *next > latest)
            .unwrap_or_else(|| latest.saturating_add(1));
        let log = WakeLog::restore(
            events,
            log_document.get("earliestRetained").and_then(Value::as_u64)?,
            next_sequence,
        );
        let feed_document = document.get("feed")?;
        let mut feed = WakeFeed::new(
            feed_document
                .get("reviewStatuses")?
                .as_array()?
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string),
        );
        let previous_document = feed_document.get("previous")?.as_object()?;
        for (task_id, entry) in previous_document {
            feed.previous.insert(
                task_id.clone(),
                super::WakeTaskState {
                    status: entry.get("status")?.as_str()?.to_string(),
                    is_blocked: entry.get("isBlocked")?.as_bool()?,
                    blocking_dependencies: string_array(entry.get("blockingDependencies")?)?,
                    missing_dependencies: string_array(entry.get("missingDependencies")?)?,
                    unanswered_questions: entry
                        .get("unansweredQuestions")?
                        .as_array()?
                        .iter()
                        .filter_map(Value::as_u64)
                        .filter_map(|value| u32::try_from(value).ok())
                        .collect(),
                    reservation: match entry.get("reservation")? {
                        Value::Null => None,
                        reservation => Some(ReservationSnapshot {
                            state: reservation.get("state")?.as_str()?.to_string(),
                            holder_subject: reservation
                                .get("holderSubject")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            generation: reservation.get("generation").and_then(Value::as_u64),
                            lease_expires_at_unix: reservation
                                .get("leaseExpiresAtUnix")
                                .and_then(Value::as_i64),
                        }),
                    },
                },
            );
        }
        feed.blocked_epochs = u64_map(feed_document.get("blockedEpochs")?)?;
        feed.review_epochs = u64_map(feed_document.get("reviewEpochs")?)?;
        let mut service = Self {
            feed,
            log,
            access: WakeAccess::new(),
            granted: HashMap::new(),
            observed: document.get("observed").and_then(Value::as_bool)?,
            dirty: false,
        };
        let granted_document = document.get("granted")?.as_object()?;
        let mut grants = BTreeMap::new();
        for (actor, visible) in granted_document {
            grants.insert(actor.clone(), string_array(visible)?.into_iter().collect());
        }
        service.refresh_grants(&grants);
        service.dirty = false;
        Some(service)
    }
}

fn string_array(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
}

fn u64_map(value: &Value) -> Option<HashMap<String, u64>> {
    value.as_object().map(|entries| {
        entries
            .iter()
            .filter_map(|(key, entry)| entry.as_u64().map(|number| (key.clone(), number)))
            .collect()
    })
}

/// Task ids the local profile lets `actor` see: tasks assigned
/// to the actor or currently reserved by the actor (the My Work
/// rule), compared through normalized principals.
#[must_use]
pub fn local_visible_task_ids(
    actor: &str,
    tasks: &[Task],
    reservation_of: &dyn Fn(&str) -> Option<ReservationSnapshot>,
) -> BTreeSet<String> {
    let wanted = hodei_boards_core::normalize_principal(actor);
    let mut visible = BTreeSet::new();
    if wanted.is_empty() {
        return visible;
    }
    for task in tasks {
        let assigned = task
            .assignee
            .iter()
            .any(|candidate| hodei_boards_core::normalize_principal(candidate) == wanted);
        let held = reservation_of(&task.id).is_some_and(|snapshot| {
            snapshot.holder_subject.as_deref().is_some_and(|holder| {
                hodei_boards_core::normalize_principal(holder) == wanted
            })
        });
        if assigned || held {
            visible.insert(task.id.clone());
        }
    }
    visible
}

/// One full delivery cycle over a project: load the corpus and
/// reservations, refresh the actor grant, observe, persist when
/// changed (before fetching, so printed or streamed events are
/// durable), then fetch after `cursor`.
///
/// # Errors
/// Returns [`WakeServiceError`] when the corpus or claims cannot
/// be read, the state file is corrupt, or a state save fails.
pub fn poll_project(
    project: &ProjectContext,
    actor: &str,
    cursor: u64,
) -> Result<WakePollOutcome, WakeServiceError> {
    let tasks = hodei_boards_backlog::task::load_tasks(project)
        .map_err(|error| WakeServiceError::Backend(error.to_string()))?;
    let store = hodei_boards_backlog::claims::FileClaimStore::for_project(project);
    let now_unix = crate::task_claims::claim_now();
    let mut reservations: BTreeMap<String, Option<ReservationSnapshot>> = BTreeMap::new();
    for task in &tasks {
        let snapshot = reservation_snapshot(&store, &task.id, now_unix)
            .map_err(|error| WakeServiceError::Backend(error.to_string()))?;
        reservations.insert(task.id.clone(), snapshot);
    }
    let reservation_of = |task_id: &str| {
        reservations
            .get(task_id)
            .cloned()
            .unwrap_or_default()
    };
    let path = WakeService::path_for(&project.backlog_path);
    let mut service = WakeService::load_or_new(
        &path,
        review_statuses_from_config(&project.config),
    )?;
    let mut grants = BTreeMap::new();
    grants.insert(
        actor.to_string(),
        local_visible_task_ids(actor, &tasks, &reservation_of),
    );
    service.refresh_grants(&grants);
    service.observe(&tasks, &project.config, &reservation_of);
    if service.dirty() {
        service.save(&path)?;
    }
    let latest_sequence = service.latest_sequence();
    let poll = service.fetch(actor, cursor);
    Ok(WakePollOutcome {
        poll,
        latest_sequence,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::{WakeDraft, WakeKind};
    use hodei_boards_backlog::questions::{TaskQuestion, TaskQuestionMessage};

    fn test_config() -> BacklogConfig {
        BacklogConfig {
            statuses: vec![
                "To Do".to_string(),
                "In Progress".to_string(),
                "In Review".to_string(),
                "Done".to_string(),
            ],
            ..BacklogConfig::default()
        }
    }

    fn task(id: &str, status: &str, dependencies: &[&str], assignee: &[&str]) -> Task {
        Task {
            id: id.to_string(),
            status: status.to_string(),
            dependencies: dependencies.iter().map(|entry| entry.to_string()).collect(),
            assignee: assignee.iter().map(|entry| entry.to_string()).collect(),
            ..Task::default()
        }
    }

    fn question(index: u32, answered: bool) -> TaskQuestion {
        TaskQuestion {
            index,
            body: format!("Question {index}?"),
            created_date: "2026-01-01".to_string(),
            author: Some("asker".to_string()),
            answer: answered.then(|| TaskQuestionMessage {
                body: "Answer.".to_string(),
                created_date: "2026-01-02".to_string(),
                author: Some("answerer".to_string()),
            }),
            decision_id: None,
            pending_decision_id: None,
            promotion_id: None,
        }
    }

    fn pending_question_task(id: &str, assignee: &[&str]) -> Task {
        let mut task = task(id, "To Do", &[], assignee);
        task.questions = vec![question(1, false)];
        task
    }

    fn no_reservations(_task_id: &str) -> Option<ReservationSnapshot> {
        None
    }

    fn grant_actor(
        service: &mut WakeService,
        actor: &str,
        tasks: &[Task],
        reservation_of: &dyn Fn(&str) -> Option<ReservationSnapshot>,
    ) {
        let mut grants = BTreeMap::new();
        grants.insert(
            actor.to_string(),
            local_visible_task_ids(actor, tasks, reservation_of),
        );
        service.refresh_grants(&grants);
    }

    fn temp_path(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "hodei-boards-wake-service-{label}-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|delta| delta.as_nanos())
                .unwrap_or_default()
        ))
    }

    /// AC2/AC4 (local scope): two actors see only their own
    /// assigned tasks' wakes, filtered before delivery.
    #[test]
    fn local_visibility_gives_each_actor_only_own_tasks() {
        let config = test_config();
        let tasks = vec![
            pending_question_task("TASK-1", &["alice"]),
            pending_question_task("TASK-2", &["@bob"]),
        ];
        let mut service = WakeService::new(review_statuses_from_config(&config));
        service.observe(&tasks, &config, &no_reservations);
        grant_actor(&mut service, "alice", &tasks, &no_reservations);
        grant_actor(&mut service, "bob", &tasks, &no_reservations);

        let alice_poll = service.fetch("alice", 0);
        assert_eq!(alice_poll.events().len(), 1, "{alice_poll:?}");
        assert_eq!(alice_poll.events()[0].kind.task_id(), "TASK-1");
        let payload = alice_poll.events()[0].to_json().to_string();
        assert!(!payload.contains("TASK-2"), "foreign payload leaked: {payload}");

        let bob_poll = service.fetch("bob", 0);
        assert_eq!(bob_poll.events().len(), 1, "{bob_poll:?}");
        assert_eq!(bob_poll.events()[0].kind.task_id(), "TASK-2");
    }

    /// AC4: a dependency clearing and a reservation change both
    /// emit typed wakes between observations, and the reserved
    /// actor gains visibility through the hold itself.
    #[test]
    fn dependency_and_reservation_transitions_emit_wakes() {
        let config = test_config();
        let blocked = vec![
            task("TASK-1", "To Do", &[], &[]),
            task("TASK-2", "To Do", &["TASK-1"], &[]),
        ];
        let mut service = WakeService::new(review_statuses_from_config(&config));
        service.observe(&blocked, &config, &no_reservations);

        let held = ReservationSnapshot {
            state: "active".to_string(),
            holder_subject: Some("alice".to_string()),
            generation: Some(1),
            lease_expires_at_unix: Some(4_102_444_800),
        };
        let reservation_of = |task_id: &str| {
            (task_id == "TASK-2").then(|| held.clone())
        };
        let resolved = vec![
            task("TASK-1", "Done", &[], &[]),
            task("TASK-2", "To Do", &["TASK-1"], &[]),
        ];
        let appended = service.observe(&resolved, &config, &reservation_of);
        let kinds: Vec<&str> = appended.iter().map(|event| event.kind.as_str()).collect();
        assert!(
            kinds.contains(&"dependency-resolved"),
            "expected dependency wake: {kinds:?}"
        );
        assert!(
            kinds.contains(&"reservation-changed"),
            "expected reservation wake: {kinds:?}"
        );
        assert!(appended
            .iter()
            .all(|event| event.suggestion_does_not_reserve));

        grant_actor(&mut service, "alice", &resolved, &reservation_of);
        let poll = service.fetch("alice", 0);
        assert!(
            poll.events()
                .iter()
                .all(|event| event.kind.task_id() == "TASK-2"),
            "holder sees only the held task's wakes: {poll:?}"
        );
        assert_eq!(poll.events().len(), 2, "{poll:?}");
    }

    /// AC1/AC2 (restart): persisted state reloads with the same
    /// sequences, re-observation appends no duplicates, and a
    /// later transition continues the numbering.
    #[test]
    fn persistence_recovers_cursor_without_duplicates() {
        let config = test_config();
        let path = temp_path("restart");
        let blocked = vec![
            task("TASK-1", "To Do", &[], &["alice"]),
            task("TASK-2", "To Do", &["TASK-1"], &["alice"]),
        ];
        let mut first = WakeService::new(review_statuses_from_config(&config));
        let appended = first.observe(&blocked, &config, &no_reservations);
        assert!(appended.is_empty(), "cold feed reports no clearing: {appended:?}");
        first.save(&path).expect("save");

        let resolved = vec![
            task("TASK-1", "Done", &[], &["alice"]),
            task("TASK-2", "To Do", &["TASK-1"], &["alice"]),
        ];
        let mut second =
            WakeService::load_or_new(&path, review_statuses_from_config(&config))
                .expect("reload");
        let appended = second.observe(&resolved, &config, &no_reservations);
        assert_eq!(appended.len(), 1, "{appended:?}");
        assert_eq!(appended[0].kind.as_str(), "dependency-resolved");
        assert_eq!(appended[0].sequence, 1);
        second.save(&path).expect("save again");

        let mut third =
            WakeService::load_or_new(&path, review_statuses_from_config(&config))
                .expect("reload again");
        let replay = third.observe(&resolved, &config, &no_reservations);
        assert!(replay.is_empty(), "replay must not duplicate: {replay:?}");
        grant_actor(&mut third, "alice", &resolved, &no_reservations);
        let missed = third.fetch("alice", 0);
        assert_eq!(missed.events().len(), 1, "{missed:?}");
        let up_to_date = third.fetch("alice", 1);
        assert_eq!(
            up_to_date,
            WakePoll::UpToDate {
                cursor_sequence: 1,
                duplicates_skipped: 1,
            }
        );
        let _ = std::fs::remove_file(&path);
    }

    /// AC3 (lagging source): past the retention cap a cursor
    /// behind the retained window declares incomplete coverage.
    #[test]
    fn retention_gap_declares_incomplete_coverage() {
        let config = test_config();
        let mut service = WakeService::new(review_statuses_from_config(&config));
        let drafts: Vec<WakeDraft> = (1..=(MAX_RETAINED_WAKE_EVENTS + 5))
            .map(|index| WakeDraft {
                operation_id: format!("wake:TASK-5:question-pending:{index}"),
                kind: WakeKind::QuestionPending {
                    task_id: "TASK-5".to_string(),
                    question_index: u32::try_from(index).expect("index fits"),
                },
                reason: "unanswered-question".to_string(),
            })
            .collect();
        service.log.append_all(drafts);
        assert!(service.apply_retention());
        let mut grants = BTreeMap::new();
        grants.insert(
            "agent-a".to_string(),
            BTreeSet::from(["TASK-5".to_string()]),
        );
        service.refresh_grants(&grants);
        let poll = service.fetch("agent-a", 2);
        assert_eq!(
            poll,
            WakePoll::Gap {
                expected_next: 3,
                earliest_available: 6,
            }
        );
        assert!(!poll.coverage_complete());
    }

    /// A corrupt state file is declared, never silently reset.
    #[test]
    fn corrupt_state_file_is_declared() {
        let path = temp_path("corrupt");
        std::fs::write(&path, "not json").expect("seed corrupt state");
        let result = WakeService::load_or_new(&path, Vec::<String>::new());
        assert!(
            matches!(result, Err(WakeServiceError::Corrupt(_))),
            "{result:?}"
        );
        let _ = std::fs::remove_file(&path);
    }
}
