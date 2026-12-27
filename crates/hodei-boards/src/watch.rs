//! Persistent driver for JSON watch streams.
//!
//! The driver owns the lifecycle of a watch: it captures termination signals,
//! notices when the process that started it ends, applies backpressure to a
//! slow consumer and stops writing when the output pipe closes. It emits one
//! complete document per change and never keeps more than one pending
//! snapshot, so a burst of edits is coalesced instead of queued.
//!
//! On top of that driver, the wake layer (HDB-101 / DIST-EVT1) turns
//! task-corpus snapshots into typed wake events — a dependency block
//! resolving, a pending question, a task entering review, a reservation
//! change — sequenced in a [`WakeLog`] with the same cursor, duplicate
//! and gap semantics as the DAE1 daemon stream
//! ([`hodei_boards_store::daemon::plan_recovery`]). Each consumer
//! resumes from its own cursor, duplicates never execute an operation
//! twice, and events are filtered by the consumer identity *before*
//! any payload is handed out: revoking an actor interrupts its
//! delivery instead of letting the client filter. Consuming a wake
//! never reserves the task; reserving stays the explicit coordinated
//! claim operation of AG1.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use hodei_boards_backlog::claims::FileClaimStore;
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::task::{ReadinessIndex, Task};
use serde_json::{json, Value};

use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;

use nix::errno::Errno;
use nix::poll::{poll, PollFd, PollFlags, PollTimeout};
use nix::sys::signal::{kill, pthread_sigmask, SigSet, SigmaskHow, Signal};
use nix::unistd::{getppid, Pid};

/// Interval between two polls of the watched inputs.
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Interval between two checks of the termination flags.
const SIGNAL_CHECK_INTERVAL: Duration = Duration::from_millis(25);

/// Why a watch ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchOutcome {
    /// The reader ended the stream without a termination request.
    Completed,
    /// SIGINT was received.
    Interrupted,
    /// SIGTERM was received.
    Terminated,
    /// The output pipe closed.
    PipeClosed,
}

impl WatchOutcome {
    /// Exit code the CLI reports for this outcome.
    #[must_use]
    pub fn exit_code(self) -> u8 {
        match self {
            Self::Completed | Self::PipeClosed => 0,
            Self::Interrupted => 130,
            Self::Terminated => 143,
        }
    }
}

/// Errors raised while the watch runs.
#[derive(Debug)]
pub enum WatchError {
    /// The reader failed; the watch stops and the message is reported.
    Read(String),
    /// The output stream failed for a reason other than a closed pipe.
    Write(String),
    /// The termination signals could not be captured.
    Signal(String),
}

impl std::fmt::Display for WatchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(message) => write!(formatter, "{message}"),
            Self::Write(message) => write!(formatter, "{message}"),
            Self::Signal(message) => write!(formatter, "{message}"),
        }
    }
}

impl std::error::Error for WatchError {}

/// Termination state captured for the lifetime of the process.
struct Termination {
    interrupt: Arc<AtomicBool>,
    terminate: Arc<AtomicBool>,
    parent: Pid,
    previous_mask: SigSet,
}

/// Blocks the termination signals and captures them in a dedicated thread.
///
/// The signals are blocked in the calling thread before the worker starts, so
/// no thread can apply the default action and the process always ends with the
/// documented exit code instead of dying from the signal.
fn capture_termination_signals() -> Result<Termination, WatchError> {
    let mut blocked = SigSet::empty();
    blocked.add(Signal::SIGINT);
    blocked.add(Signal::SIGTERM);
    let mut previous_mask = SigSet::empty();
    pthread_sigmask(
        SigmaskHow::SIG_BLOCK,
        Some(&blocked),
        Some(&mut previous_mask),
    )
    .map_err(|error| WatchError::Signal(format!("cannot block termination signals: {error}")))?;
    let interrupt = Arc::new(AtomicBool::new(false));
    let terminate = Arc::new(AtomicBool::new(false));
    let worker_interrupt = Arc::clone(&interrupt);
    let worker_terminate = Arc::clone(&terminate);
    thread::spawn(move || loop {
        match blocked.wait() {
            Ok(Signal::SIGINT) => worker_interrupt.store(true, Ordering::SeqCst),
            Ok(Signal::SIGTERM) => worker_terminate.store(true, Ordering::SeqCst),
            Ok(_) => {}
            Err(Errno::EINTR) => continue,
            Err(_) => break,
        }
    });
    Ok(Termination {
        interrupt,
        terminate,
        parent: getppid(),
        previous_mask,
    })
}

/// Reports whether the process that started the watch is still alive.
fn parent_alive(parent: Pid) -> bool {
    if getppid() != parent {
        return false;
    }
    match kill(parent, None::<Signal>) {
        Ok(()) => true,
        Err(Errno::ESRCH) => false,
        Err(_) => true,
    }
}

/// Size and timestamps of one watched entry.
///
/// Timestamps are kept in nanoseconds because the modification and change
/// times are compared at subsecond precision, like the millisecond timestamps
/// of the original: a rewrite that keeps the size and happens inside the same
/// second must still move the signature.
type PathSignature = (String, u64, i128, i128, i128);

/// Signature of the watched inputs.
///
/// The size and the three timestamps of every entry are compared: the
/// modification time, the creation time and the inode change time. The last
/// one also moves when a copy keeps the modification time, so a change that
/// only rewrites the content is still detected.
fn input_signature(inputs: &[PathBuf]) -> Vec<PathSignature> {
    let mut signature: Vec<PathSignature> = Vec::new();
    for path in inputs {
        signature.push(describe_path(path));
        let Ok(entries) = std::fs::read_dir(path) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for name in names {
            signature.push(describe_path(&path.join(&name)));
        }
    }
    signature
}

/// Nanoseconds since the Unix epoch, or zero when the timestamp is unavailable.
fn timestamp_nanos(time: io::Result<std::time::SystemTime>) -> i128 {
    time.ok()
        .and_then(|moment| {
            moment
                .duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|delta| delta.as_nanos() as i128)
        })
        .unwrap_or_default()
}

/// Size and timestamps of one path, used to detect content changes.
fn describe_path(path: &PathBuf) -> PathSignature {
    let Ok(metadata) = std::fs::metadata(path) else {
        return (path.to_string_lossy().into_owned(), 0, 0, 0, 0);
    };
    let modified = timestamp_nanos(metadata.modified());
    let created = timestamp_nanos(metadata.created());
    let changed = i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec());
    (
        path.to_string_lossy().into_owned(),
        metadata.len(),
        modified,
        created,
        changed,
    )
}

/// Reports whether the output pipe is still open.
///
/// A closed pipe is detected without writing a document, so the watch ends
/// even when nothing changed since the last emission.
fn output_open() -> bool {
    let stdout = std::io::stdout();
    let mut descriptors = [PollFd::new(stdout.as_fd(), PollFlags::POLLOUT)];
    match poll(&mut descriptors, PollTimeout::ZERO) {
        Ok(count) if count > 0 => {
            let events = descriptors[0].revents().unwrap_or(PollFlags::empty());
            !(events.contains(PollFlags::POLLERR) || events.contains(PollFlags::POLLHUP))
        }
        Ok(_) => true,
        Err(_) => true,
    }
}

/// Writes one complete document to the standard output.
fn write_document(value: &str) -> io::Result<()> {
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    handle.write_all(value.as_bytes())?;
    handle.flush()
}

/// Driver of a JSON watch stream.
#[derive(Debug)]
pub struct WatchDriver {
    poll_interval: Duration,
}

impl Default for WatchDriver {
    fn default() -> Self {
        Self::new()
    }
}

impl WatchDriver {
    /// Creates a driver with the default poll interval.
    #[must_use]
    pub fn new() -> Self {
        Self {
            poll_interval: DEFAULT_POLL_INTERVAL,
        }
    }

    /// Replaces the poll interval between two reads.
    #[must_use]
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }

    /// Runs the watch until a termination request, a closed pipe or the end of
    /// the reader.
    ///
    /// The reader returns the complete document to emit, or `None` when the
    /// stream is over. A document equal to the previous one is not written
    /// again, so only real changes reach the consumer.
    pub fn run(
        &mut self,
        read: &mut dyn FnMut() -> Result<Option<String>, WatchError>,
        inputs: &[PathBuf],
    ) -> Result<WatchOutcome, WatchError> {
        let termination = capture_termination_signals()?;
        let result = self.run_loop(read, inputs, &termination);
        let _ = pthread_sigmask(
            SigmaskHow::SIG_SETMASK,
            Some(&termination.previous_mask),
            None,
        );
        result
    }

    fn run_loop(
        &self,
        read: &mut dyn FnMut() -> Result<Option<String>, WatchError>,
        inputs: &[PathBuf],
        termination: &Termination,
    ) -> Result<WatchOutcome, WatchError> {
        let mut previous: Option<String> = None;
        let mut signature = input_signature(inputs);
        let mut pending = true;
        loop {
            if termination.interrupt.load(Ordering::SeqCst) {
                return Ok(WatchOutcome::Interrupted);
            }
            if termination.terminate.load(Ordering::SeqCst) {
                return Ok(WatchOutcome::Terminated);
            }
            if !parent_alive(termination.parent) {
                return Ok(WatchOutcome::Terminated);
            }
            if !output_open() {
                return Ok(WatchOutcome::PipeClosed);
            }
            let current = input_signature(inputs);
            if current != signature {
                signature = current;
                pending = true;
            }
            if pending {
                pending = false;
                let Some(value) = read()? else {
                    return Ok(WatchOutcome::Completed);
                };
                if previous.as_deref() != Some(value.as_str()) {
                    if let Some(outcome) = self.write_with_backpressure(&value, termination)? {
                        return Ok(outcome);
                    }
                    previous = Some(value);
                }
            }
            thread::sleep(self.poll_interval);
        }
    }

    /// Writes one document while a slow consumer drains the pipe.
    ///
    /// The write runs in its own thread so a termination request is observed
    /// even when the consumer stopped reading. Only one write is in flight, so
    /// the driver never builds a queue of pending documents.
    fn write_with_backpressure(
        &self,
        value: &str,
        termination: &Termination,
    ) -> Result<Option<WatchOutcome>, WatchError> {
        let (sender, receiver) = mpsc::channel::<io::Result<()>>();
        let payload = value.to_string();
        thread::spawn(move || {
            let result = write_document(&payload);
            let _ = sender.send(result);
        });
        loop {
            match receiver.recv_timeout(SIGNAL_CHECK_INTERVAL) {
                Ok(Ok(())) => return Ok(None),
                Ok(Err(error)) if error.kind() == io::ErrorKind::BrokenPipe => {
                    return Ok(Some(WatchOutcome::PipeClosed));
                }
                Ok(Err(error)) => return Err(WatchError::Write(error.to_string())),
                Err(RecvTimeoutError::Timeout) => {
                    if termination.interrupt.load(Ordering::SeqCst) {
                        return Ok(Some(WatchOutcome::Interrupted));
                    }
                    if termination.terminate.load(Ordering::SeqCst) {
                        return Ok(Some(WatchOutcome::Terminated));
                    }
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(WatchError::Write(
                        "the watch writer stopped before the document was complete".to_string(),
                    ));
                }
            }
        }
    }
}

// --- Wake events (HDB-101 / DIST-EVT1) ---
//
// The snapshot driver above keeps emitting whole documents. The wake
// layer below composes the same corpus snapshots into typed,
// sequenced transitions so agents wake only when eligible work
// appears: a cleared dependency block, a pending question, a review
// entry or a reservation change.

/// Maximum accepted length of one wake actor identity.
pub const MAX_WAKE_ACTOR_LEN: usize = 512;
/// Maximum accepted length of one wake operation identity.
pub const MAX_WAKE_OPERATION_LEN: usize = 1024;

/// Why an agent should wake for one task.
///
/// Every variant names the task it concerns so the identity filter
/// can drop the event before any payload reaches an actor that may
/// not read that task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WakeKind {
    /// A dependency block cleared: the task was blocked by unfinished
    /// dependencies and now resolves. Carries the dependencies that
    /// finished in this transition.
    DependencyResolved {
        /// Task whose block cleared.
        task_id: String,
        /// Dependencies that were blocking and are now finished.
        resolved_dependencies: Vec<String>,
    },
    /// A new unanswered question appeared on the task.
    QuestionPending {
        /// Task carrying the question.
        task_id: String,
        /// Question number within the task.
        question_index: u32,
    },
    /// The task entered a review status configured for wakes.
    ReviewPending {
        /// Task entering review.
        task_id: String,
        /// Review status as written on the task.
        status: String,
    },
    /// The reservation (claim) of the task changed hands, was
    /// released, expired or quarantined.
    ReservationChanged {
        /// Reserved task.
        task_id: String,
        /// Derived reservation state (`active`, `released`,
        /// `expired` or `quarantined`).
        state: String,
        /// Holder subject of the current record, when one exists.
        holder_subject: Option<String>,
        /// Generation of the current record, when one exists.
        generation: Option<u64>,
        /// Lease expiry (Unix seconds), when a record exists.
        lease_expires_at_unix: Option<i64>,
    },
}

impl WakeKind {
    /// Stable wire name of this wake kind.
    #[must_use]
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::DependencyResolved { .. } => "dependency-resolved",
            Self::QuestionPending { .. } => "question-pending",
            Self::ReviewPending { .. } => "review-pending",
            Self::ReservationChanged { .. } => "reservation-changed",
        }
    }

    /// Task this wake concerns (the identity-filter key).
    #[must_use]
    pub fn task_id(&self) -> &str {
        match self {
            Self::DependencyResolved { task_id, .. }
            | Self::QuestionPending { task_id, .. }
            | Self::ReviewPending { task_id, .. }
            | Self::ReservationChanged { task_id, .. } => task_id,
        }
    }
}

/// One sequenced wake transition in a [`WakeLog`].
///
/// `operation_id` is the stable identity of the transition: replayed
/// deliveries (duplicates, reconnects from an older cursor) carry the
/// same identity, and consumers execute each identity at most once.
/// `suggestion_does_not_reserve` is always `true`: consuming a wake
/// never reserves the task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeEvent {
    /// Log sequence (cursor position), assigned by [`WakeLog::append`].
    pub sequence: u64,
    /// Stable operation identity used for execution deduplication.
    pub operation_id: String,
    /// Wake kind and payload.
    pub kind: WakeKind,
    /// Plain motive of the transition (for example
    /// `dependencies-resolved:TASK-1,TASK-2`).
    pub reason: String,
    /// Always `true`: a wake suggests work, it never reserves it.
    pub suggestion_does_not_reserve: bool,
}

impl WakeEvent {
    /// JSON document one wake consumer receives for this event.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut document = json!({
            "sequence": self.sequence,
            "operationId": self.operation_id,
            "kind": self.kind.as_str(),
            "taskId": self.kind.task_id(),
            "reason": self.reason,
            "suggestionDoesNotReserve": self.suggestion_does_not_reserve,
        });
        let Some(object) = document.as_object_mut() else {
            return document;
        };
        match &self.kind {
            WakeKind::DependencyResolved {
                resolved_dependencies,
                ..
            } => {
                object.insert(
                    "resolvedDependencies".to_string(),
                    json!(resolved_dependencies),
                );
            }
            WakeKind::QuestionPending { question_index, .. } => {
                object.insert("questionIndex".to_string(), json!(question_index));
            }
            WakeKind::ReviewPending { status, .. } => {
                object.insert("status".to_string(), json!(status));
            }
            WakeKind::ReservationChanged {
                state,
                holder_subject,
                generation,
                lease_expires_at_unix,
                ..
            } => {
                object.insert("reservationState".to_string(), json!(state));
                object.insert("holderSubject".to_string(), json!(holder_subject));
                object.insert("generation".to_string(), json!(generation));
                object.insert(
                    "leaseExpiresAtUnix".to_string(),
                    json!(lease_expires_at_unix),
                );
            }
        }
        document
    }
}

/// One wake transition before the log assigns its sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeDraft {
    /// Stable operation identity (deduplication key).
    pub operation_id: String,
    /// Wake kind and payload.
    pub kind: WakeKind,
    /// Plain motive of the transition.
    pub reason: String,
}

/// Comparable reservation state of one task between two snapshots.
///
/// The feed compares snapshots by value, so a holder change, a
/// release, an expiry or a quarantine each surface as exactly one
/// [`WakeKind::ReservationChanged`] draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReservationSnapshot {
    /// Derived state (`active`, `released`, `expired`, `quarantined`).
    pub state: String,
    /// Holder subject of the current record.
    pub holder_subject: Option<String>,
    /// Generation of the current record.
    pub generation: Option<u64>,
    /// Lease expiry (Unix seconds) of the current record.
    pub lease_expires_at_unix: Option<i64>,
}

/// Reads the current reservation of `task_id` from a claim store.
///
/// A corrupt record is an error (the store is fail-closed), never a
/// silently free task.
pub fn reservation_snapshot(
    store: &FileClaimStore,
    task_id: &str,
    now_unix: i64,
) -> Result<Option<ReservationSnapshot>, hodei_boards_backlog::claims::ClaimStoreError> {
    let Some(record) = store.current(task_id)? else {
        return Ok(None);
    };
    let state = if record.quarantined || record.unresolved_operations > 0 {
        "quarantined"
    } else if record.status == "released" {
        "released"
    } else if now_unix >= record.lease_expires_at_unix {
        "expired"
    } else {
        "active"
    };
    Ok(Some(ReservationSnapshot {
        state: state.to_string(),
        holder_subject: record.holder_subject,
        generation: Some(record.generation),
        lease_expires_at_unix: Some(record.lease_expires_at_unix),
    }))
}

/// Review statuses a project configuration suggests for wakes: its
/// configured statuses whose name mentions review (any case).
/// Projects without such a status configure
/// [`WakeFeed::new`] explicitly instead.
#[must_use]
pub fn review_statuses_from_config(config: &BacklogConfig) -> Vec<String> {
    config
        .statuses
        .iter()
        .filter(|status| status.to_lowercase().contains("review"))
        .cloned()
        .collect()
}

/// Per-task state remembered between two observations.
#[derive(Debug, Clone, PartialEq, Eq)]
struct WakeTaskState {
    status: String,
    is_blocked: bool,
    blocking_dependencies: Vec<String>,
    missing_dependencies: Vec<String>,
    unanswered_questions: BTreeSet<u32>,
    reservation: Option<ReservationSnapshot>,
}

/// Diffs successive task-corpus snapshots into wake drafts.
///
/// The feed is pure over its inputs: the caller loads the corpus
/// (exactly like the snapshot watch driver does) and supplies the
/// current reservation of each task, so observation never writes
/// tasks or claims. A first observation reports conditions already
/// present (pending questions, review entries, live reservations);
/// a dependency-block clearing is only reported as a transition
/// between two observations.
#[derive(Debug)]
pub struct WakeFeed {
    review_statuses: BTreeSet<String>,
    previous: BTreeMap<String, WakeTaskState>,
    blocked_epochs: HashMap<String, u64>,
    review_epochs: HashMap<String, u64>,
}

impl WakeFeed {
    /// Creates an empty feed waking on tasks that enter any of
    /// `review_statuses` (compared case-insensitively, trimmed).
    #[must_use]
    pub fn new(review_statuses: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            review_statuses: review_statuses
                .into_iter()
                .map(|status| status.into().trim().to_lowercase())
                .filter(|status| !status.is_empty())
                .collect(),
            previous: BTreeMap::new(),
            blocked_epochs: HashMap::new(),
            review_epochs: HashMap::new(),
        }
    }

    /// Configured review statuses, normalized for comparison.
    #[must_use]
    pub fn review_statuses(&self) -> &BTreeSet<String> {
        &self.review_statuses
    }

    /// Diffs one corpus snapshot against the previous observation.
    ///
    /// `reservation_of` returns the current reservation snapshot of
    /// a task id (`None` when the task is unreserved). Drafts come
    /// back in task-id order; the caller sequences them through a
    /// [`WakeLog`]. Tasks that disappear produce no draft.
    pub fn observe(
        &mut self,
        tasks: &[Task],
        config: &BacklogConfig,
        reservation_of: &dyn Fn(&str) -> Option<ReservationSnapshot>,
    ) -> Vec<WakeDraft> {
        let readiness_index = ReadinessIndex::new(tasks, config);
        let mut current: BTreeMap<String, WakeTaskState> = BTreeMap::new();
        for task in tasks {
            if task.id.is_empty() || current.contains_key(&task.id) {
                continue;
            }
            let readiness = readiness_index.readiness(task, config);
            current.insert(
                task.id.clone(),
                WakeTaskState {
                    status: task.status.clone(),
                    is_blocked: readiness.is_blocked,
                    blocking_dependencies: readiness.blocking_dependencies,
                    missing_dependencies: readiness.missing_dependencies,
                    unanswered_questions: task
                        .questions
                        .iter()
                        .filter(|question| question.answer.is_none())
                        .map(|question| question.index)
                        .collect(),
                    reservation: reservation_of(&task.id),
                },
            );
        }
        let mut drafts = Vec::new();
        for (task_id, now) in &current {
            let before = self.previous.get(task_id);
            // Blocked epochs distinguish a repeated block/resolve
            // cycle: each entry into the blocked state mints a new
            // epoch, so operation identities never collide across
            // cycles.
            let was_blocked = before.is_some_and(|state| state.is_blocked);
            if now.is_blocked && !was_blocked {
                *self.blocked_epochs.entry(task_id.clone()).or_insert(0) += 1;
            }
            if was_blocked && !now.is_blocked {
                let mut resolved: Vec<String> = before
                    .map(|state| {
                        state
                            .blocking_dependencies
                            .iter()
                            .filter(|dependency| !now.blocking_dependencies.contains(dependency))
                            .cloned()
                            .chain(
                                state
                                    .missing_dependencies
                                    .iter()
                                    .filter(|dependency| {
                                        !now.missing_dependencies.contains(dependency)
                                    })
                                    .cloned(),
                            )
                            .collect()
                    })
                    .unwrap_or_default();
                resolved.sort();
                resolved.dedup();
                if !resolved.is_empty() {
                    let epoch = self.blocked_epochs.get(task_id).copied().unwrap_or(0);
                    drafts.push(WakeDraft {
                        operation_id: format!(
                            "wake:{task_id}:dependency-resolved:{epoch}:{}",
                            resolved.join(",")
                        ),
                        kind: WakeKind::DependencyResolved {
                            task_id: task_id.clone(),
                            resolved_dependencies: resolved.clone(),
                        },
                        reason: format!("dependencies-resolved:{}", resolved.join(",")),
                    });
                }
            }
            let known_questions: BTreeSet<u32> = before
                .map(|state| state.unanswered_questions.clone())
                .unwrap_or_default();
            for question_index in &now.unanswered_questions {
                if !known_questions.contains(question_index) {
                    drafts.push(WakeDraft {
                        operation_id: format!("wake:{task_id}:question-pending:{question_index}"),
                        kind: WakeKind::QuestionPending {
                            task_id: task_id.clone(),
                            question_index: *question_index,
                        },
                        reason: "unanswered-question".to_string(),
                    });
                }
            }
            let entered_review = self
                .review_statuses
                .contains(&now.status.trim().to_lowercase())
                && before.map_or(true, |state| state.status != now.status);
            if entered_review {
                let review_epoch = self.review_epochs.entry(task_id.clone()).or_insert(0);
                *review_epoch += 1;
                let review_epoch = *review_epoch;
                drafts.push(WakeDraft {
                    operation_id: format!(
                        "wake:{task_id}:review-pending:{review_epoch}:{}",
                        now.status
                    ),
                    kind: WakeKind::ReviewPending {
                        task_id: task_id.clone(),
                        status: now.status.clone(),
                    },
                    reason: format!("entered-review-status:{}", now.status),
                });
            }
            let previous_reservation = before.and_then(|state| state.reservation.clone());
            if previous_reservation != now.reservation {
                let (state, holder, generation, lease) = match &now.reservation {
                    Some(snapshot) => (
                        snapshot.state.clone(),
                        snapshot.holder_subject.clone(),
                        snapshot.generation,
                        snapshot.lease_expires_at_unix,
                    ),
                    None => ("free".to_string(), None, None, None),
                };
                drafts.push(WakeDraft {
                    operation_id: format!(
                        "wake:{task_id}:reservation-changed:{state}:{}:{}",
                        generation.map_or_else(|| "-".to_string(), |value| value.to_string()),
                        lease.map_or_else(|| "-".to_string(), |value| value.to_string())
                    ),
                    kind: WakeKind::ReservationChanged {
                        task_id: task_id.clone(),
                        state: state.clone(),
                        holder_subject: holder,
                        generation,
                        lease_expires_at_unix: lease,
                    },
                    reason: format!("reservation-{state}"),
                });
            }
        }
        self.previous = current;
        drafts
    }
}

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

/// Identity-based visibility registry for wake consumers.
///
/// Maps a verified actor identity to the task ids it may read.
/// Hosted surfaces fill it from their authorizer; the local profile
/// fills it from its declared actor scope. Filtering happens here,
/// before delivery: an event whose task the actor cannot read never
/// leaves the consumer, so no payload reaches an unauthorized actor
/// for the client to filter out afterwards. Clones share one
/// registry, so revoking an actor takes effect on live consumers.
#[derive(Debug, Clone, Default)]
pub struct WakeAccess {
    grants: Arc<Mutex<HashMap<String, BTreeSet<String>>>>,
}

impl WakeAccess {
    /// Creates an empty registry (no actor registered).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock_grants(&self) -> std::sync::MutexGuard<'_, HashMap<String, BTreeSet<String>>> {
        self.grants
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Grants `actor` visibility of `task_ids`, registering the actor.
    ///
    /// Returns `false` without registering when the actor identity
    /// is empty, overlong or contains control characters.
    pub fn grant(
        &self,
        actor: &str,
        task_ids: impl IntoIterator<Item = impl Into<String>>,
    ) -> bool {
        if actor.is_empty()
            || actor.len() > MAX_WAKE_ACTOR_LEN
            || actor.chars().any(char::is_control)
        {
            return false;
        }
        let mut grants = self.lock_grants();
        let visible = grants.entry(actor.to_string()).or_default();
        visible.extend(
            task_ids
                .into_iter()
                .map(Into::into)
                .filter(|task_id| !task_id.is_empty()),
        );
        true
    }

    /// Revokes every visibility of `actor` and unregisters it: live
    /// consumers of that actor stop receiving events immediately.
    pub fn revoke_actor(&self, actor: &str) {
        self.lock_grants().remove(actor);
    }

    /// Revokes only `task_id` for `actor`; the actor stays registered.
    pub fn revoke_task(&self, actor: &str, task_id: &str) {
        if let Some(visible) = self.lock_grants().get_mut(actor) {
            visible.remove(task_id);
        }
    }

    /// Whether `actor` is registered (may hold a wake subscription).
    #[must_use]
    pub fn actor_registered(&self, actor: &str) -> bool {
        self.lock_grants().contains_key(actor)
    }

    /// Whether `actor` may read `task_id` right now.
    #[must_use]
    pub fn can_read(&self, actor: &str, task_id: &str) -> bool {
        self.lock_grants()
            .get(actor)
            .is_some_and(|visible| visible.contains(task_id))
    }
}

/// Outcome of one [`WakeConsumer::fetch`].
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

/// One actor's wake consumer: its own cursor plus the set of
/// operation identities it already executed.
///
/// Two consumers over one log resume independently; a consumer that
/// reconnects and replays from an older cursor re-receives the same
/// operation identities, and [`Self::execute`] refuses to run any of
/// them twice. The executed set is the consumer session dedupe
/// authority; a durable consumer persists cursor and executed
/// identities together.
#[derive(Debug)]
pub struct WakeConsumer {
    actor: String,
    access: WakeAccess,
    cursor: u64,
    executed_operations: HashSet<String>,
}

impl WakeConsumer {
    /// Creates a consumer for `actor` starting before the first event.
    #[must_use]
    pub fn new(actor: impl Into<String>, access: WakeAccess) -> Self {
        Self::with_cursor(actor, access, 0)
    }

    /// Creates a consumer resuming after `cursor` (last consumed
    /// sequence; events at or below it count as duplicates).
    #[must_use]
    pub fn with_cursor(actor: impl Into<String>, access: WakeAccess, cursor: u64) -> Self {
        Self {
            actor: actor.into(),
            access,
            cursor,
            executed_operations: HashSet::new(),
        }
    }

    /// Actor identity this consumer delivers for.
    #[must_use]
    pub fn actor(&self) -> &str {
        &self.actor
    }

    /// Last consumed sequence of this consumer.
    #[must_use]
    pub fn cursor(&self) -> u64 {
        self.cursor
    }

    /// Moves the cursor to `sequence` (reconnect replay): the next
    /// fetch re-offers retained events after it, and the executed
    /// set still prevents any operation from running twice.
    pub fn resume_from(&mut self, sequence: u64) {
        self.cursor = sequence;
    }

    /// Fetches the events this actor may execute next.
    ///
    /// Order of the checks matters: a revoked actor gets
    /// [`WakePoll::Revoked`] and no payload at all; a cursor behind
    /// the retained window gets [`WakePoll::Gap`] (incomplete
    /// coverage) and no payload; otherwise only events the actor
    /// may read and has not executed are returned, and the cursor
    /// advances past every retained event — invisible events are
    /// consumed silently, never delivered.
    pub fn fetch(&mut self, log: &WakeLog) -> WakePoll {
        if !self.access.actor_registered(&self.actor) {
            return WakePoll::Revoked {
                actor: self.actor.clone(),
            };
        }
        let expected_next = self.cursor.saturating_add(1);
        if self.cursor > 0 && log.earliest_available() > expected_next {
            return WakePoll::Gap {
                expected_next,
                earliest_available: log.earliest_available(),
            };
        }
        let mut duplicates_skipped = 0usize;
        let mut ready = Vec::new();
        for event in log.events() {
            if event.sequence <= self.cursor {
                duplicates_skipped += 1;
                continue;
            }
            if self.executed_operations.contains(&event.operation_id) {
                continue;
            }
            if !self.access.can_read(&self.actor, event.kind.task_id()) {
                continue;
            }
            ready.push(event.clone());
        }
        self.cursor = self.cursor.max(log.latest_sequence());
        if ready.is_empty() {
            WakePoll::UpToDate {
                cursor_sequence: self.cursor,
                duplicates_skipped,
            }
        } else {
            WakePoll::Ready(ready)
        }
    }

    /// Executes `handler` once per not-yet-executed operation in
    /// `events`, in order, and returns how many ran. Replayed or
    /// duplicated deliveries of an executed operation are skipped:
    /// one operation identity yields at most one execution.
    pub fn execute(&mut self, events: &[WakeEvent], handler: &mut dyn FnMut(&WakeEvent)) -> usize {
        let mut executed = 0usize;
        for event in events {
            if event.operation_id.is_empty()
                || event.operation_id.len() > MAX_WAKE_OPERATION_LEN
                || self.executed_operations.contains(&event.operation_id)
            {
                continue;
            }
            handler(event);
            self.executed_operations.insert(event.operation_id.clone());
            executed += 1;
        }
        executed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hodei_boards_backlog::questions::{TaskQuestion, TaskQuestionMessage};
    use std::sync::atomic::AtomicUsize;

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

    fn task(id: &str, status: &str, dependencies: &[&str]) -> Task {
        Task {
            id: id.to_string(),
            status: status.to_string(),
            dependencies: dependencies.iter().map(|entry| entry.to_string()).collect(),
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

    fn draft(operation_id: &str, kind: WakeKind) -> WakeDraft {
        WakeDraft {
            operation_id: operation_id.to_string(),
            kind,
            reason: "test-transition".to_string(),
        }
    }

    fn no_reservations(_task_id: &str) -> Option<ReservationSnapshot> {
        None
    }

    /// AC1 journey: resolving a dependency emits a sequenced
    /// transition with its motive, and consuming it reserves
    /// nothing in the real claim store.
    #[test]
    fn dependency_resolution_emits_cursor_and_reason_without_reserving() {
        let unique = format!(
            "hodei-boards-wake-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|delta| delta.as_nanos())
                .unwrap_or_default()
        );
        let backlog_path = std::env::temp_dir().join(unique).join("backlog");
        std::fs::create_dir_all(&backlog_path).expect("backlog dir");
        let store = FileClaimStore::new(&backlog_path);
        let config = test_config();
        let mut feed = WakeFeed::new(review_statuses_from_config(&config));
        let reservation_of = |task_id: &str| {
            reservation_snapshot(&store, task_id, 1_700_000_000).expect("reservation read")
        };

        let blocked = vec![
            task("TASK-1", "To Do", &[]),
            task("TASK-2", "To Do", &["TASK-1"]),
        ];
        let first = feed.observe(&blocked, &config, &reservation_of);
        assert!(
            first
                .iter()
                .all(|draft| draft.kind.as_str() != "dependency-resolved"),
            "a first observation cannot report a clearing: {first:?}"
        );

        let resolved = vec![
            task("TASK-1", "Done", &[]),
            task("TASK-2", "To Do", &["TASK-1"]),
        ];
        let drafts = feed.observe(&resolved, &config, &reservation_of);
        assert_eq!(drafts.len(), 1, "expected one transition: {drafts:?}");
        assert_eq!(drafts[0].reason, "dependencies-resolved:TASK-1");
        assert_eq!(
            drafts[0].kind,
            WakeKind::DependencyResolved {
                task_id: "TASK-2".to_string(),
                resolved_dependencies: vec!["TASK-1".to_string()],
            }
        );

        let mut log = WakeLog::new();
        let stored = log.append_all(drafts);
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].sequence, 1, "the transition carries a cursor");
        assert!(stored[0].suggestion_does_not_reserve);
        let document = stored[0].to_json();
        assert_eq!(document["sequence"], 1);
        assert_eq!(document["taskId"], "TASK-2");
        assert_eq!(document["reason"], "dependencies-resolved:TASK-1");
        assert_eq!(document["suggestionDoesNotReserve"], true);
        assert_eq!(document["resolvedDependencies"], json!(["TASK-1"]));

        let access = WakeAccess::new();
        assert!(access.grant("agent-a", ["TASK-1", "TASK-2"]));
        let mut consumer = WakeConsumer::new("agent-a", access);
        let poll = consumer.fetch(&log);
        assert!(matches!(poll, WakePoll::Ready(_)), "{poll:?}");
        let executions = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&executions);
        let ran = consumer.execute(poll.events(), &mut |event| {
            counter.fetch_add(1, Ordering::SeqCst);
            assert_eq!(event.kind.as_str(), "dependency-resolved");
        });
        assert_eq!(ran, 1);
        assert_eq!(executions.load(Ordering::SeqCst), 1);
        assert_eq!(
            store.current("TASK-2").expect("claim read"),
            None,
            "consuming the wake must not reserve the task"
        );
        let _ = std::fs::remove_dir_all(backlog_path.parent().expect("temp parent"));
    }

    /// AC2: two consumers resume from distinct cursors, and
    /// duplicates plus a reconnect replay never execute one
    /// operation twice.
    #[test]
    fn two_consumers_recover_from_distinct_cursors_without_duplicate_executions() {
        let mut log = WakeLog::new();
        log.append_all(vec![
            draft(
                "wake:TASK-9:question-pending:1",
                WakeKind::QuestionPending {
                    task_id: "TASK-9".to_string(),
                    question_index: 1,
                },
            ),
            draft(
                "wake:TASK-9:question-pending:2",
                WakeKind::QuestionPending {
                    task_id: "TASK-9".to_string(),
                    question_index: 2,
                },
            ),
            draft(
                "wake:TASK-9:review-pending:1:In Review",
                WakeKind::ReviewPending {
                    task_id: "TASK-9".to_string(),
                    status: "In Review".to_string(),
                },
            ),
        ]);
        let access = WakeAccess::new();
        assert!(access.grant("agent-a", ["TASK-9"]));
        assert!(access.grant("agent-b", ["TASK-9"]));

        let mut first = WakeConsumer::new("agent-a", access.clone());
        let poll = first.fetch(&log);
        assert_eq!(poll.events().len(), 3);
        let mut runs_a = 0usize;
        assert_eq!(first.execute(poll.events(), &mut |_event| runs_a += 1), 3);
        assert_eq!(first.cursor(), 3);

        // Second consumer resumes after sequence 2: only the third
        // transition is fresh for it.
        let mut second = WakeConsumer::with_cursor("agent-b", access, 2);
        let poll_b = second.fetch(&log);
        assert_eq!(poll_b.events().len(), 1);
        assert_eq!(poll_b.events()[0].sequence, 3);
        let mut runs_b = 0usize;
        assert_eq!(
            second.execute(poll_b.events(), &mut |_event| runs_b += 1),
            1
        );

        // Duplicate delivery of the same batch never re-executes.
        let replay: Vec<WakeEvent> = log.events().to_vec();
        assert_eq!(
            first.execute(&replay, &mut |_event| runs_a += 1),
            0,
            "duplicates must not execute twice"
        );
        assert_eq!(runs_a, 3);

        // Reconnect with a rewound cursor: operations already
        // executed stay executed; the ones this consumer missed
        // (seq 1-2 for agent-b) execute exactly once.
        second.resume_from(0);
        let poll_b2 = second.fetch(&log);
        assert_eq!(poll_b2.events().len(), 2);
        assert_eq!(
            second.execute(poll_b2.events(), &mut |_event| runs_b += 1),
            2
        );
        assert_eq!(runs_b, 3);
        second.resume_from(0);
        let poll_b3 = second.fetch(&log);
        assert!(matches!(poll_b3, WakePoll::UpToDate { .. }), "{poll_b3:?}");
        assert_eq!(second.execute(&replay, &mut |_event| runs_b += 1), 0);
        assert_eq!(runs_b, 3);
    }

    /// AC3 (identity): filtering happens before delivery — an actor
    /// never receives another task's payload — and revoking the
    /// actor interrupts its delivery entirely.
    #[test]
    fn identity_filter_hides_payloads_and_revocation_interrupts_delivery() {
        let mut log = WakeLog::new();
        log.append_all(vec![
            draft(
                "wake:TASK-1:question-pending:1",
                WakeKind::QuestionPending {
                    task_id: "TASK-1".to_string(),
                    question_index: 1,
                },
            ),
            draft(
                "wake:TASK-2:question-pending:1",
                WakeKind::QuestionPending {
                    task_id: "TASK-2".to_string(),
                    question_index: 1,
                },
            ),
        ]);
        let access = WakeAccess::new();
        assert!(access.grant("alice", ["TASK-1"]));
        assert!(access.grant("bob", ["TASK-1", "TASK-2"]));
        let mut alice = WakeConsumer::new("alice", access.clone());
        let mut bob = WakeConsumer::new("bob", access.clone());

        let poll_alice = alice.fetch(&log);
        assert_eq!(poll_alice.events().len(), 1);
        let payload =
            serde_json::to_string(&poll_alice.events()[0].to_json()).expect("payload json");
        assert!(payload.contains("TASK-1"));
        assert!(
            !payload.contains("TASK-2"),
            "hidden payload leaked: {payload}"
        );
        let poll_bob = bob.fetch(&log);
        assert_eq!(poll_bob.events().len(), 2);

        access.revoke_actor("alice");
        log.append(draft(
            "wake:TASK-1:question-pending:2",
            WakeKind::QuestionPending {
                task_id: "TASK-1".to_string(),
                question_index: 2,
            },
        ));
        let revoked_poll = alice.fetch(&log);
        assert_eq!(
            revoked_poll,
            WakePoll::Revoked {
                actor: "alice".to_string()
            }
        );
        assert!(revoked_poll.events().is_empty());
        // Bob is unaffected by alice's revocation.
        let poll_bob2 = bob.fetch(&log);
        assert_eq!(poll_bob2.events().len(), 1);

        access.revoke_task("bob", "TASK-1");
        log.append(draft(
            "wake:TASK-1:question-pending:3",
            WakeKind::QuestionPending {
                task_id: "TASK-1".to_string(),
                question_index: 3,
            },
        ));
        let poll_bob3 = bob.fetch(&log);
        assert!(
            poll_bob3.events().is_empty(),
            "revoked task must not be delivered: {poll_bob3:?}"
        );
    }

    /// AC3 (lagging source): a consumer whose cursor fell behind
    /// the retained window sees an explicit gap with incomplete
    /// coverage, never a silent up-to-date.
    #[test]
    fn lagging_consumer_sees_incomplete_coverage_gap() {
        let mut log = WakeLog::new();
        for index in 1..=5u32 {
            log.append(draft(
                &format!("wake:TASK-5:question-pending:{index}"),
                WakeKind::QuestionPending {
                    task_id: "TASK-5".to_string(),
                    question_index: index,
                },
            ));
        }
        let access = WakeAccess::new();
        assert!(access.grant("agent-a", ["TASK-5"]));
        let mut lagging = WakeConsumer::with_cursor("agent-a", access.clone(), 2);
        log.retain_from(4);
        assert_eq!(log.earliest_available(), 4);
        let poll = lagging.fetch(&log);
        assert_eq!(
            poll,
            WakePoll::Gap {
                expected_next: 3,
                earliest_available: 4,
            }
        );
        assert!(!poll.coverage_complete(), "a gap is incomplete coverage");
        assert!(poll.events().is_empty());
        assert_eq!(lagging.cursor(), 2, "a gap must not advance the cursor");

        // A fresh consumer adopts the retained window as its base,
        // mirroring the DAE1 first-sync rule.
        let mut fresh = WakeConsumer::new("agent-a", access);
        let fresh_poll = fresh.fetch(&log);
        assert_eq!(fresh_poll.events().len(), 2);
        assert!(fresh_poll.coverage_complete());
    }

    /// The feed widens watch to questions, reviews and reservations,
    /// and stays silent when nothing changed.
    #[test]
    fn feed_emits_question_review_and_reservation_transitions() {
        let config = test_config();
        let mut feed = WakeFeed::new(["In Review"]);
        let reserved = |_task_id: &str| {
            Some(ReservationSnapshot {
                state: "active".to_string(),
                holder_subject: Some("agent-x".to_string()),
                generation: Some(1),
                lease_expires_at_unix: Some(1_800_000_000),
            })
        };
        let before = vec![task("TASK-1", "To Do", &[])];
        let first = feed.observe(&before, &config, &no_reservations);
        assert!(first.is_empty(), "nothing changed yet: {first:?}");

        let mut after_task = task("TASK-1", "In Review", &[]);
        after_task.questions.push(question(1, false));
        let drafts = feed.observe(&[after_task.clone()], &config, &reserved);
        let kinds: Vec<&str> = drafts.iter().map(|draft| draft.kind.as_str()).collect();
        assert_eq!(
            kinds,
            ["question-pending", "review-pending", "reservation-changed"]
        );
        assert_eq!(
            drafts[2].kind,
            WakeKind::ReservationChanged {
                task_id: "TASK-1".to_string(),
                state: "active".to_string(),
                holder_subject: Some("agent-x".to_string()),
                generation: Some(1),
                lease_expires_at_unix: Some(1_800_000_000),
            }
        );
        assert_eq!(drafts[2].reason, "reservation-active");

        let repeated = feed.observe(&[after_task.clone()], &config, &reserved);
        assert!(repeated.is_empty(), "unchanged snapshot: {repeated:?}");

        after_task.questions[0] = question(1, true);
        let answered = feed.observe(&[after_task], &config, &reserved);
        assert!(
            answered
                .iter()
                .all(|draft| draft.kind.as_str() != "question-pending"),
            "answering must not re-wake: {answered:?}"
        );
    }

    /// Configuration helper and actor validation edges.
    #[test]
    fn review_statuses_from_config_and_actor_validation() {
        let config = test_config();
        assert_eq!(
            review_statuses_from_config(&config),
            ["In Review".to_string()]
        );
        let access = WakeAccess::new();
        assert!(!access.grant("", ["TASK-1"]));
        assert!(!access.grant("bad\nactor", ["TASK-1"]));
        assert!(!access.actor_registered(""));
        let mut unregistered = WakeConsumer::new("ghost", access);
        let log = WakeLog::new();
        assert_eq!(
            unregistered.fetch(&log),
            WakePoll::Revoked {
                actor: "ghost".to_string()
            }
        );
    }
}
