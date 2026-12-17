//! Persistent driver for JSON watch streams.
//!
//! The driver owns the lifecycle of a watch: it captures termination signals,
//! notices when the process that started it ends, applies backpressure to a
//! slow consumer and stops writing when the output pipe closes. It emits one
//! complete document per change and never keeps more than one pending
//! snapshot, so a burst of edits is coalesced instead of queued.

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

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
