//! Inter-process filesystem locks and revision hashing for task mutations.
//!
//! Lock files use the same filesystem representation as the pinned upstream
//! implementation (a directory under the backlog `.locks` folder; creation
//! locks use the Git common directory when available). A lock directory is
//! created atomically with `mkdir` and the holder refreshes its mtime while
//! held (heartbeat) so the upstream `proper-lockfile` implementation does not
//! treat an active lock as stale. Task and content locks never reclaim an
//! existing directory: any existing directory is contention. The project
//! create lock reclaims a directory whose mtime is older than the stale
//! interval (10 s), matching upstream recovery of a crashed holder.
//!
//! Ownership is tracked through the directory mtime and inode, the same
//! signal upstream uses, so no extra entries are written inside the lock
//! directory (upstream reclaims with plain `rmdir`). A guard only releases the
//! directory while its recorded inode and mtime are still the current ones and
//! the heartbeat is healthy. Release captures the directory with an atomic
//! rename to a private tombstone and removes it only when the captured inode
//! and mtime are still the holder's own; a foreign lock captured or acquired
//! during release is restored or left untouched, never deleted. Mutations fail
//! closed before committing.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hodei_boards_fs::rename_noreplace;

use crate::project::ProjectContext;

/// Default timeout for the project create lock.
pub const DEFAULT_CREATE_LOCK_TIMEOUT_MS: u64 = 30_000;
/// Default delay between create-lock retries.
pub const DEFAULT_CREATE_LOCK_RETRY_DELAY_MS: u64 = 100;
/// Default stale interval understood by the upstream lock implementation.
pub const DEFAULT_LOCK_STALE_MS: u64 = 10_000;
/// Interval at which a held Rust lock refreshes its directory mtime.
const LOCK_HEARTBEAT_INTERVAL_MS: u64 = 2_000;

/// Message reported when the create lock is held past its timeout.
pub const CREATE_LOCK_ERROR_MESSAGE: &str =
    "Another task create/promote/demote operation is already in progress. Please try again.";
/// Message reported when the create lock is lost before a write commits.
pub const CREATE_LOCK_LOST_MESSAGE: &str =
    "The create lock was lost before the task file could be written; retry when appropriate.";

/// Typed lock failures with the contract messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockError {
    /// Another process held the create lock until the timeout elapsed.
    CreateTimeout,
    /// The create lock was interrupted or could not be acquired.
    Create(String),
    /// Another process currently edits the same task file.
    TaskContended {
        /// Task identifier shown in the message.
        task_id: String,
    },
    /// The task file disappeared while acquiring its lock.
    TaskMoved {
        /// Task identifier shown in the message.
        task_id: String,
    },
    /// The lock could not be created or removed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system error message.
        message: String,
    },
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CreateTimeout => f.write_str(CREATE_LOCK_ERROR_MESSAGE),
            Self::Create(message) => f.write_str(message),
            Self::TaskContended { task_id } => write!(
                f,
                "Edit failed: {task_id} is being modified by another process; retry if appropriate."
            ),
            Self::TaskMoved { task_id } => {
                write!(
                    f,
                    "Edit failed: {task_id} was moved or removed by another process."
                )
            }
            Self::Io { path, message } => write!(f, "Cannot access {path}: {message}"),
        }
    }
}

impl std::error::Error for LockError {}

/// Options for acquiring the project create lock.
#[derive(Debug, Clone, Copy)]
pub struct CreateLockOptions {
    /// Total time to wait for the lock before failing.
    pub timeout_ms: u64,
    /// Delay between acquisition attempts.
    pub retry_delay_ms: u64,
    /// Age after which the project create lock is reclaimed as stale; task
    /// and content locks never reclaim existing directories.
    pub stale_ms: u64,
}

impl Default for CreateLockOptions {
    fn default() -> Self {
        Self {
            timeout_ms: DEFAULT_CREATE_LOCK_TIMEOUT_MS,
            retry_delay_ms: DEFAULT_CREATE_LOCK_RETRY_DELAY_MS,
            stale_ms: DEFAULT_LOCK_STALE_MS,
        }
    }
}

type LockIdentity = Option<(u64, u64)>;

fn metadata_identity(metadata: &fs::Metadata) -> LockIdentity {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((metadata.dev(), metadata.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

#[derive(Debug)]
struct LockOwnership {
    last_mtime: Mutex<SystemTime>,
    /// Directory identity captured at acquisition. The directory inode makes a
    /// recreated lock distinguishable even if its mtime is set to the same
    /// value, so a reclaimed lock is never mistaken for the original one.
    identity: LockIdentity,
    /// Maximum age allowed for the recorded mtime while we still claim the
    /// lock: half of the upstream stale interval leaves a wide margin so no
    /// compliant holder can consider the lock stale during our check, write
    /// or release.
    freshness_window: Duration,
    compromised: AtomicBool,
}

impl LockOwnership {
    fn new(lock_dir: &Path, stale_ms: u64) -> std::io::Result<Arc<Self>> {
        let metadata = fs::metadata(lock_dir)?;
        let mtime = metadata.modified()?;
        let stale = Duration::from_millis(stale_ms.max(2_000));
        Ok(Arc::new(Self {
            last_mtime: Mutex::new(mtime),
            identity: metadata_identity(&metadata),
            freshness_window: stale / 2,
            compromised: AtomicBool::new(false),
        }))
    }

    fn is_fresh(&self, current: SystemTime) -> bool {
        SystemTime::now()
            .duration_since(current)
            .map_or(true, |age| age < self.freshness_window)
    }

    fn identity_matches(&self, metadata: &fs::Metadata) -> bool {
        match (self.identity, metadata_identity(metadata)) {
            (Some(expected), Some(current)) => expected == current,
            _ => true,
        }
    }

    fn is_owned(&self, lock_dir: &Path) -> bool {
        let Ok(last) = self.last_mtime.lock() else {
            return false;
        };
        if self.compromised.load(Ordering::SeqCst) {
            return false;
        }
        match fs::metadata(lock_dir) {
            Ok(metadata) => match metadata.modified() {
                Ok(current) => {
                    current == *last && self.identity_matches(&metadata) && self.is_fresh(current)
                }
                Err(_) => false,
            },
            Err(_) => false,
        }
    }

    fn tombstone_is_owned(&self, tombstone: &Path) -> bool {
        let Ok(last) = self.last_mtime.lock() else {
            return false;
        };
        if self.compromised.load(Ordering::SeqCst) {
            return false;
        }
        match fs::metadata(tombstone) {
            Ok(metadata) => match metadata.modified() {
                Ok(current) => {
                    current == *last && self.identity_matches(&metadata) && self.is_fresh(current)
                }
                Err(_) => false,
            },
            Err(_) => false,
        }
    }

    fn refresh(&self, lock_dir: &Path) -> bool {
        let Ok(mut last) = self.last_mtime.lock() else {
            self.compromised.store(true, Ordering::SeqCst);
            return false;
        };
        if self.compromised.load(Ordering::SeqCst) {
            return false;
        }
        match fs::metadata(lock_dir) {
            Ok(metadata)
                if metadata.modified().is_ok_and(|current| {
                    current == *last && self.identity_matches(&metadata) && self.is_fresh(current)
                }) => {}
            _ => {
                self.compromised.store(true, Ordering::SeqCst);
                return false;
            }
        }
        match fs::File::open(lock_dir)
            .and_then(|file| file.set_modified(SystemTime::now()))
            .and_then(|()| fs::metadata(lock_dir).and_then(|meta| meta.modified()))
        {
            Ok(updated) => {
                *last = updated;
                true
            }
            Err(_) => {
                self.compromised.store(true, Ordering::SeqCst);
                false
            }
        }
    }
}

static RELEASE_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn release_tombstone_path(lock_dir: &Path) -> Option<PathBuf> {
    let name = lock_dir.file_name()?.to_str()?;
    let parent = lock_dir.parent()?;
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = RELEASE_COUNTER.fetch_add(1, Ordering::SeqCst);
    Some(parent.join(format!(
        ".{name}.release-{}-{nanos}-{counter}",
        std::process::id()
    )))
}

struct LockHeartbeat {
    sender: Option<mpsc::Sender<()>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl fmt::Debug for LockHeartbeat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LockHeartbeat")
    }
}

impl LockHeartbeat {
    fn start(lock_dir: &Path, ownership: Arc<LockOwnership>) -> Self {
        let (sender, receiver) = mpsc::channel::<()>();
        let path = lock_dir.to_path_buf();
        let handle = thread::spawn(move || loop {
            match receiver.recv_timeout(Duration::from_millis(LOCK_HEARTBEAT_INTERVAL_MS)) {
                Err(RecvTimeoutError::Timeout) => {
                    if !ownership.refresh(&path) {
                        break;
                    }
                }
                Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
            }
        });
        Self {
            sender: Some(sender),
            handle: Some(handle),
        }
    }
}

impl Drop for LockHeartbeat {
    fn drop(&mut self) {
        if let Some(sender) = self.sender.take() {
            let _ = sender.send(());
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Debug)]
struct OwnedLock {
    lock_dir: PathBuf,
    ownership: Arc<LockOwnership>,
    heartbeat: Option<LockHeartbeat>,
}

impl OwnedLock {
    fn create(lock_dir: &Path, stale_ms: u64) -> Result<Option<Self>, LockError> {
        if let Some(parent) = lock_dir.parent() {
            fs::create_dir_all(parent).map_err(|error| io(parent, error))?;
        }
        match fs::create_dir(lock_dir) {
            Ok(()) => {
                let ownership = match LockOwnership::new(lock_dir, stale_ms) {
                    Ok(ownership) => ownership,
                    Err(error) => {
                        let _ = fs::remove_dir(lock_dir);
                        return Err(io(lock_dir, error));
                    }
                };
                let heartbeat = LockHeartbeat::start(lock_dir, Arc::clone(&ownership));
                Ok(Some(Self {
                    lock_dir: lock_dir.to_path_buf(),
                    ownership,
                    heartbeat: Some(heartbeat),
                }))
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(None),
            Err(error) => Err(io(lock_dir, error)),
        }
    }

    fn is_owned(&self) -> bool {
        self.ownership.is_owned(&self.lock_dir)
    }

    fn release(&mut self) {
        drop(self.heartbeat.take());
        self.release_with_hooks(&|| {}, &|| {});
    }

    /// Releases the lock without ever removing a foreign lock directory.
    ///
    /// After the ownership check the directory is captured with an atomic
    /// rename to a private tombstone path. The captured directory is removed
    /// only when its inode and mtime are still the recorded ones; otherwise it
    /// belongs to another holder and is restored with RENAME_NOREPLACE, so a
    /// lock acquired during the capture is never overwritten or deleted. A
    /// foreign tombstone that cannot be restored is left in place as evidence
    /// instead of being deleted.
    fn release_with_hooks(&mut self, after_check: &dyn Fn(), after_capture: &dyn Fn()) {
        if !self.is_owned() {
            return;
        }
        after_check();
        let Some(tombstone) = release_tombstone_path(&self.lock_dir) else {
            return;
        };
        if fs::rename(&self.lock_dir, &tombstone).is_err() {
            return;
        }
        after_capture();
        if self.ownership.tombstone_is_owned(&tombstone) {
            let _ = fs::remove_dir(&tombstone);
        } else {
            let _ = rename_noreplace(&tombstone, &self.lock_dir);
        }
    }
}

impl Drop for OwnedLock {
    fn drop(&mut self) {
        self.release();
    }
}

/// Guard that releases the create lock when dropped.
#[derive(Debug)]
pub struct CreateLockGuard {
    inner: OwnedLock,
}

impl CreateLockGuard {
    /// Fails closed when the held create lock was replaced or its heartbeat
    /// could not keep it fresh, so no mutation commits without ownership.
    pub fn ensure_owned(&self) -> Result<(), LockError> {
        if self.inner.is_owned() {
            Ok(())
        } else {
            Err(LockError::Create(CREATE_LOCK_LOST_MESSAGE.to_string()))
        }
    }
}

/// Guard that releases the per-task lock when dropped.
#[derive(Debug)]
pub struct TaskLockGuard {
    inner: OwnedLock,
    task_id: String,
}

impl TaskLockGuard {
    /// Fails closed when the held task lock was replaced or its heartbeat
    /// could not keep it fresh, so no edit commits without ownership.
    pub(crate) fn ensure_owned(&self) -> Result<(), LockError> {
        if self.inner.is_owned() {
            Ok(())
        } else {
            Err(LockError::TaskContended {
                task_id: self.task_id.clone(),
            })
        }
    }
}

fn io(path: &Path, error: std::io::Error) -> LockError {
    LockError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

fn git_common_dir(project: &ProjectContext) -> Option<PathBuf> {
    if project.config.filesystem_only == Some(true) {
        return None;
    }
    let output = Command::new("git")
        .args(["rev-parse", "--git-common-dir"])
        .current_dir(&project.root)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if value.is_empty() {
        return None;
    }
    let path = Path::new(&value);
    Some(if path.is_absolute() {
        path.to_path_buf()
    } else {
        project.root.join(path)
    })
}

/// Returns the lock directory used by the project create lock.
#[must_use]
pub fn create_lock_path(project: &ProjectContext) -> PathBuf {
    if let Some(common) = git_common_dir(project) {
        return common.join("backlog.md").join("locks").join("create");
    }
    project.backlog_path.join(".locks").join("create")
}

/// Normalizes a task ID into the portable lock filename used upstream.
#[must_use]
pub fn task_lock_name(task_id: &str) -> String {
    let mut key = String::new();
    let mut last_dash = false;
    for ch in task_id.trim().to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-') {
            key.push(ch);
            last_dash = false;
        } else if !last_dash {
            key.push('-');
            last_dash = true;
        }
    }
    let key = key.trim_start_matches('.').to_string();
    if key.is_empty() {
        "task-unknown".to_string()
    } else {
        format!("task-{key}")
    }
}

/// Returns the lock directory used for one task.
#[must_use]
pub fn task_lock_path(project: &ProjectContext, task_id: &str) -> PathBuf {
    project
        .backlog_path
        .join(".locks")
        .join(task_lock_name(task_id))
}

fn try_create_lock_dir(
    lock_dir: &Path,
    stale_ms: u64,
) -> Result<Option<CreateLockGuard>, LockError> {
    if let Some(inner) = OwnedLock::create(lock_dir, stale_ms)? {
        return Ok(Some(CreateLockGuard { inner }));
    }
    // The upstream lock reclaims a lock directory whose mtime is older than
    // the stale interval: a crashed holder leaves no heartbeat and any later
    // writer recovers the project instead of waiting forever. An active
    // holder refreshes the mtime every heartbeat, so a fresh lock is never
    // reclaimed here.
    let stale = Duration::from_millis(stale_ms.max(2_000));
    let is_stale = fs::metadata(lock_dir)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| SystemTime::now().duration_since(modified).ok())
        .is_some_and(|age| age >= stale);
    if !is_stale {
        return Ok(None);
    }
    // The lock directory is empty; rmdir is atomic and a competing reclaimer
    // that loses the race simply observes contention on the next attempt.
    let _ = fs::remove_dir(lock_dir);
    Ok(OwnedLock::create(lock_dir, stale_ms)?.map(|inner| CreateLockGuard { inner }))
}

/// Acquires the project create lock with the default timeout policy.
///
/// Returns the typed create-lock error when the lock remains held past the
/// timeout. A create lock directory older than the stale interval is reclaimed,
/// matching recovery of a crashed upstream holder.
pub fn acquire_create_lock(project: &ProjectContext) -> Result<CreateLockGuard, LockError> {
    acquire_create_lock_with(project, CreateLockOptions::default())
}

/// Acquires the project create lock with explicit options.
pub fn acquire_create_lock_with(
    project: &ProjectContext,
    options: CreateLockOptions,
) -> Result<CreateLockGuard, LockError> {
    let lock_dir = create_lock_path(project);
    let started = Instant::now();
    let timeout = Duration::from_millis(options.timeout_ms);
    let delay = Duration::from_millis(options.retry_delay_ms.max(1));
    loop {
        if let Some(guard) = try_create_lock_dir(&lock_dir, options.stale_ms)? {
            return Ok(guard);
        }
        if started.elapsed() >= timeout {
            return Err(LockError::CreateTimeout);
        }
        thread::sleep(delay);
    }
}

/// Acquires a project create lock at an explicit lock directory.
///
/// This is the explicit-root form used by records stored outside a `ProjectContext`, such as workspace records.
pub fn acquire_create_lock_at(lock_dir: &Path) -> Result<CreateLockGuard, LockError> {
    let options = CreateLockOptions::default();
    let started = Instant::now();
    let timeout = Duration::from_millis(options.timeout_ms);
    let delay = Duration::from_millis(options.retry_delay_ms.max(1));
    loop {
        if let Some(guard) = try_create_lock_dir(lock_dir, options.stale_ms)? {
            return Ok(guard);
        }
        if started.elapsed() >= timeout {
            return Err(LockError::CreateTimeout);
        }
        thread::sleep(delay);
    }
}

/// Acquires the per-task edit lock fail-fast, without waiting on contention.
///
/// The file must exist: a vanished file yields the moved-or-removed error the
/// upstream contract reports after re-reading under the lock.
pub fn acquire_task_lock(
    project: &ProjectContext,
    task_id: &str,
    file_path: &Path,
) -> Result<TaskLockGuard, LockError> {
    if !file_path.exists() {
        return Err(LockError::TaskMoved {
            task_id: task_id.to_string(),
        });
    }
    let lock_dir = task_lock_path(project, task_id);
    match OwnedLock::create(&lock_dir, DEFAULT_LOCK_STALE_MS)? {
        Some(inner) => Ok(TaskLockGuard {
            inner,
            task_id: task_id.to_string(),
        }),
        None => Err(LockError::TaskContended {
            task_id: task_id.to_string(),
        }),
    }
}

/// Guard that releases a content-record lock when dropped.
#[derive(Debug)]
pub struct ContentRecordLockGuard {
    inner: OwnedLock,
    entity_id: String,
}

impl ContentRecordLockGuard {
    /// Fails closed when the held record lock was replaced or lost.
    pub(crate) fn ensure_owned(&self) -> Result<(), LockError> {
        if self.inner.is_owned() {
            Ok(())
        } else {
            Err(LockError::TaskContended {
                task_id: self.entity_id.clone(),
            })
        }
    }
}

/// Portable lock name for one content-record identity, matching upstream.
///
/// Upstream hashes any identity whose sanitized form differs from the exact
/// spelling, such as a file-path key, so distinct identities cannot collide on
/// one lock directory. Identities that already fit keep the readable name.
#[must_use]
pub fn content_record_lock_name(scope: &str, entity_id: &str) -> String {
    let trimmed = entity_id.trim().to_lowercase();
    let mut key = String::new();
    let mut last_dash = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '.' | '_' | '-') {
            key.push(ch);
            last_dash = false;
        } else if !last_dash {
            key.push('-');
            last_dash = true;
        }
    }
    let key = key.trim_start_matches('.').to_string();
    let empty = key.is_empty();
    let readable = format!("{scope}-{}", if empty { "unknown" } else { key.as_str() });
    if !empty && key == trimmed && readable.len() <= 255 && !readable.ends_with('.') {
        readable
    } else {
        format!("{scope}-{}", sha256_hex(entity_id.as_bytes()))
    }
}

/// Returns the lock directory for one content record under an explicit
/// backlog root, so workspace records reuse the same rules.
#[must_use]
pub fn content_record_lock_path(backlog_path: &Path, scope: &str, entity_id: &str) -> PathBuf {
    backlog_path
        .join(".locks")
        .join(content_record_lock_name(scope, entity_id))
}

/// Acquires the per-record edit lock fail-fast, before resolving a filename
/// that another edit can rename. Existing lock directories are contention;
/// the upstream stale reclaim is not performed by this lock implementation.
pub fn acquire_content_record_lock(
    backlog_path: &Path,
    scope: &str,
    entity_id: &str,
) -> Result<ContentRecordLockGuard, LockError> {
    let lock_dir = content_record_lock_path(backlog_path, scope, entity_id);
    match OwnedLock::create(&lock_dir, DEFAULT_LOCK_STALE_MS)? {
        Some(inner) => Ok(ContentRecordLockGuard {
            inner,
            entity_id: entity_id.to_string(),
        }),
        None => Err(LockError::TaskContended {
            task_id: entity_id.to_string(),
        }),
    }
}

/// Computes the lowercase hexadecimal SHA-256 digest of raw bytes.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut message = bytes.to_vec();
    let bit_len = (bytes.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in message.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (index, word) in chunk.chunks_exact(4).enumerate() {
            w[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = state;
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }
    let mut out = String::with_capacity(64);
    for word in state {
        out.push_str(&format!("{word:08x}"));
    }
    out
}

/// Formats the current UTC instant as `YYYY-MM-DDTHH:MM:SSZ`.
#[must_use]
pub fn utc_now_timestamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    format_utc_seconds(seconds)
}

/// Formats seconds since the Unix epoch as `YYYY-MM-DDTHH:MM:SSZ`.
#[must_use]
pub fn format_utc_seconds(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    let day_seconds = seconds % 86_400;
    let hour = day_seconds / 3_600;
    let minute = (day_seconds % 3_600) / 60;
    let second = day_seconds % 60;
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_lock_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let counter = TEST_COUNTER.fetch_add(1, Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "hodei-locks-{tag}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("create temp root");
        root.join("lock")
    }

    fn replace_lock_dir(lock_dir: &Path, mtime: SystemTime) -> SystemTime {
        let _ = fs::remove_dir(lock_dir);
        fs::create_dir(lock_dir).expect("recreate lock dir");
        fs::File::open(lock_dir)
            .expect("open lock dir")
            .set_modified(mtime)
            .expect("set mtime");
        fs::metadata(lock_dir)
            .expect("metadata")
            .modified()
            .expect("modified")
    }

    fn cleanup(lock_dir: &Path) {
        if let Some(parent) = lock_dir.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }

    #[test]
    fn guard_releases_own_lock_on_drop() {
        let lock_dir = temp_lock_dir("own");
        let lock = OwnedLock::create(&lock_dir, DEFAULT_LOCK_STALE_MS)
            .expect("create lock")
            .expect("acquired");
        assert!(lock.is_owned());
        assert!(lock_dir.is_dir());
        drop(lock);
        assert!(!lock_dir.exists(), "own lock is removed on drop");
        cleanup(&lock_dir);
    }

    #[test]
    fn guard_keeps_replaced_foreign_lock_and_reports_lost_ownership() {
        let lock_dir = temp_lock_dir("foreign");
        let mut lock = OwnedLock::create(&lock_dir, DEFAULT_LOCK_STALE_MS)
            .expect("create lock")
            .expect("acquired");
        let foreign = SystemTime::now() + Duration::from_secs(60);
        let stored = replace_lock_dir(&lock_dir, foreign);
        assert!(!lock.is_owned(), "replaced lock is no longer owned");
        lock.release();
        assert!(lock_dir.is_dir(), "foreign lock must not be removed");
        let after = fs::metadata(&lock_dir)
            .expect("metadata")
            .modified()
            .expect("modified");
        assert_eq!(after, stored);
        cleanup(&lock_dir);
    }

    #[test]
    fn heartbeat_refreshes_own_lock_and_stops_after_replacement() {
        let lock_dir = temp_lock_dir("heartbeat");
        let lock = OwnedLock::create(&lock_dir, DEFAULT_LOCK_STALE_MS)
            .expect("create lock")
            .expect("acquired");
        let initial = fs::metadata(&lock_dir)
            .expect("metadata")
            .modified()
            .expect("modified");
        thread::sleep(Duration::from_millis(LOCK_HEARTBEAT_INTERVAL_MS + 600));
        let refreshed = fs::metadata(&lock_dir)
            .expect("metadata")
            .modified()
            .expect("modified");
        assert!(lock.is_owned());
        assert!(refreshed > initial, "heartbeat refreshes own lock mtime");
        let foreign = SystemTime::now() + Duration::from_secs(60);
        let stored = replace_lock_dir(&lock_dir, foreign);
        assert!(!lock.is_owned());
        thread::sleep(Duration::from_millis(LOCK_HEARTBEAT_INTERVAL_MS + 600));
        let after = fs::metadata(&lock_dir)
            .expect("metadata")
            .modified()
            .expect("modified");
        assert_eq!(after, stored, "heartbeat must not refresh a foreign lock");
        drop(lock);
        assert!(lock_dir.is_dir(), "lost lock must not be removed on drop");
        cleanup(&lock_dir);
    }

    #[test]
    fn stale_owned_lock_fails_closed_without_refresh_or_removal() {
        let lock_dir = temp_lock_dir("stale");
        let lock = OwnedLock::create(&lock_dir, DEFAULT_LOCK_STALE_MS)
            .expect("create lock")
            .expect("acquired");
        let old = SystemTime::now() - Duration::from_secs(6);
        fs::File::open(&lock_dir)
            .expect("open lock dir")
            .set_modified(old)
            .expect("age lock");
        let stored = fs::metadata(&lock_dir)
            .expect("metadata")
            .modified()
            .expect("modified");
        *lock.ownership.last_mtime.lock().expect("mutex") = stored;
        assert!(
            !lock.is_owned(),
            "lock older than half the stale interval is not owned"
        );
        assert!(
            !lock.ownership.refresh(&lock_dir),
            "heartbeat must not revive a stale lock"
        );
        assert!(lock.ownership.compromised.load(Ordering::SeqCst));
        drop(lock);
        assert!(lock_dir.is_dir(), "stale lock must not be removed on drop");
        cleanup(&lock_dir);
    }

    #[test]
    fn replaced_lock_with_same_mtime_is_not_owned() {
        let lock_dir = temp_lock_dir("same-mtime");
        let lock = OwnedLock::create(&lock_dir, DEFAULT_LOCK_STALE_MS)
            .expect("create lock")
            .expect("acquired");
        let recorded = fs::metadata(&lock_dir)
            .expect("metadata")
            .modified()
            .expect("modified");
        replace_lock_dir(&lock_dir, recorded);
        assert!(
            !lock.is_owned(),
            "a recreated lock directory is foreign even with the same mtime"
        );
        drop(lock);
        assert!(
            lock_dir.is_dir(),
            "foreign lock must not be removed on drop"
        );
        cleanup(&lock_dir);
    }

    #[test]
    fn release_never_removes_foreign_lock_acquired_after_ownership_check() {
        let lock_dir = temp_lock_dir("release-race");
        let mut lock = OwnedLock::create(&lock_dir, DEFAULT_LOCK_STALE_MS)
            .expect("create lock")
            .expect("acquired");
        let foreign = SystemTime::now() + Duration::from_secs(60);
        let stored = std::cell::Cell::new(None);
        lock.release_with_hooks(
            &|| {
                // Simulates the holder being suspended after the ownership
                // check while the stale lock is reclaimed and reacquired.
                stored.set(Some(replace_lock_dir(&lock_dir, foreign)));
            },
            &|| {},
        );
        assert!(lock_dir.is_dir(), "foreign lock must survive release");
        let after = fs::metadata(&lock_dir)
            .expect("metadata")
            .modified()
            .expect("modified");
        assert_eq!(Some(after), stored.get(), "foreign mtime must be untouched");
        let tombstones: Vec<_> = fs::read_dir(lock_dir.parent().expect("parent"))
            .expect("read parent")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".release-"))
            .collect();
        assert!(
            tombstones.is_empty(),
            "foreign lock must be restored, not parked"
        );
        drop(lock);
        assert!(lock_dir.is_dir(), "foreign lock must remain after drop");
        cleanup(&lock_dir);
    }

    #[test]
    fn release_keeps_new_lock_acquired_during_capture() {
        let lock_dir = temp_lock_dir("release-capture");
        let mut lock = OwnedLock::create(&lock_dir, DEFAULT_LOCK_STALE_MS)
            .expect("create lock")
            .expect("acquired");
        let foreign = SystemTime::now() + Duration::from_secs(120);
        let stored = std::cell::Cell::new(None);
        lock.release_with_hooks(&|| {}, &|| {
            // Simulates another process acquiring the freed path right
            // after the holder captures its own directory.
            fs::create_dir(&lock_dir).expect("acquire foreign lock");
            fs::File::open(&lock_dir)
                .expect("open foreign lock")
                .set_modified(foreign)
                .expect("set foreign mtime");
            stored.set(Some(
                fs::metadata(&lock_dir)
                    .expect("foreign metadata")
                    .modified()
                    .expect("foreign modified"),
            ));
        });
        assert!(lock_dir.is_dir(), "new lock must survive the release");
        let after = fs::metadata(&lock_dir)
            .expect("metadata")
            .modified()
            .expect("modified");
        assert_eq!(
            Some(after),
            stored.get(),
            "new lock mtime must be untouched"
        );
        let tombstones: Vec<_> = fs::read_dir(lock_dir.parent().expect("parent"))
            .expect("read parent")
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().contains(".release-"))
            .collect();
        assert!(
            tombstones.is_empty(),
            "the holder's own captured directory must be removed"
        );
        drop(lock);
        assert!(lock_dir.is_dir(), "new lock must remain after drop");
        cleanup(&lock_dir);
    }
}
