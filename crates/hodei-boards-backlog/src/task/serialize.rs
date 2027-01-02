//! Rebuildable on-disk task-cache serialization (HDB-153): the only
//! writing this module family does (`write_task_cache_atomic` plus
//! the binary encode/decode below). It persists parsed tasks and
//! freshness stamps outside the canonical task tree; it never
//! renders Markdown, so task documents stay owned by the preserving
//! writer in `crate::mutate`.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use super::identity::compare_task_ids;
use super::{
    ChecklistItem, LifecycleDateOrigin, LifecycleStamp, Task, TaskLoadMode, TaskReadOutcome,
};

// ---------------------------------------------------------------------------
// Rebuildable on-disk task cache (HDB-21 continuation).
//
// One binary cache file per tasks directory lives OUTSIDE the canonical
// task tree, in the user cache area: `$HODEI_BOARDS_CACHE_DIR` when set,
// else `$XDG_CACHE_HOME/hodei-boards`, else `~/.cache/hodei-boards`. The
// file name carries an FNV-1a hash of the tasks directory path (which sits
// under the project root), and the file header repeats that path so a hash
// collision can never serve another project's tasks. Set
// `HODEI_BOARDS_NO_CACHE=1` to disable the cache entirely.
//
// Freshness: every entry stores a stamp of its source file (size, mtime in
// seconds+nanoseconds, inode and permission mode). A hot load stats every
// current file and reuses the cached parse only when the stamp matches
// exactly; changed, added and renamed files are reparsed individually and
// deleted files drop out of the manifest. Any cache failure (missing,
// corrupt, unwritable) degrades silently to the direct read and rebuilds
// on the next write. Declared limit: a content change that preserves size,
// mtime, inode and mode at once is not detected until the cache is deleted
// or `HODEI_BOARDS_NO_CACHE` is used.
//
// Concurrency: writes go to a unique temporary file in the cache directory
// and are published with an atomic rename, so concurrent readers only ever
// observe a complete old or complete new cache file and concurrent writers
// never interleave bytes (last rename wins).
// ---------------------------------------------------------------------------

const CACHE_MAGIC: &[u8; 8] = b"HBCACH01";
const CACHE_VERSION: u32 = 2;
pub(super) const CACHE_MIN_ENTRIES: usize = 64;
const CACHE_ENV_DIR: &str = "HODEI_BOARDS_CACHE_DIR";
const CACHE_ENV_DISABLE: &str = "HODEI_BOARDS_NO_CACHE";
static CACHE_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Freshness stamp of one task file, as stored in the cache manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FileStamp {
    pub(super) size: u64,
    pub(super) mtime_secs: i64,
    pub(super) mtime_nanos: u32,
    pub(super) inode: u64,
    pub(super) mode: u32,
}

fn stamp_of_metadata(metadata: &fs::Metadata) -> FileStamp {
    let (mtime_secs, mtime_nanos) = match metadata.modified() {
        Ok(time) => match time.duration_since(UNIX_EPOCH) {
            Ok(duration) => (duration.as_secs() as i64, duration.subsec_nanos()),
            Err(error) => {
                let duration = error.duration();
                if duration.subsec_nanos() == 0 {
                    (-(duration.as_secs() as i64), 0)
                } else {
                    (
                        -(duration.as_secs() as i64) - 1,
                        1_000_000_000 - duration.subsec_nanos(),
                    )
                }
            }
        },
        Err(_) => (0, 0),
    };
    #[cfg(unix)]
    let (inode, mode) = {
        use std::os::unix::fs::MetadataExt;
        (metadata.ino(), metadata.mode())
    };
    #[cfg(not(unix))]
    let (inode, mode) = (0u64, 0u32);
    FileStamp {
        size: metadata.len(),
        mtime_secs,
        mtime_nanos,
        inode,
        mode,
    }
}

fn stamp_of(path: &Path) -> Option<FileStamp> {
    fs::metadata(path)
        .ok()
        .map(|metadata| stamp_of_metadata(&metadata))
}

/// Whether an environment switch disables the on-disk cache entirely:
/// `HODEI_BOARDS_NO_CACHE`, or the hosted multi-principal profile
/// (HDB-27/HST-03), where the cache is keyed only by tasks-directory
/// path and must never serve parsed records in a process that answers
/// for several principals. The hosted composition sets
/// HODEI_BOARDS_HOSTED_MODE and uses its own principal+revision keyed
/// in-memory cache instead; the local single-principal profile is
/// unaffected when the variable is absent.
fn cache_disabled_by_env() -> bool {
    if std::env::var_os(CACHE_ENV_DISABLE).is_some_and(|value| !value.is_empty() && value != "0") {
        return true;
    }
    std::env::var_os("HODEI_BOARDS_HOSTED_MODE")
        .is_some_and(|value| !value.is_empty() && value != "0")
}

/// Base cache directory from the environment, or `None` when the cache is
/// disabled or no cache home can be determined (direct read then applies).
fn cache_base_dir() -> Option<PathBuf> {
    if cache_disabled_by_env() {
        return None;
    }
    if let Some(dir) = std::env::var_os(CACHE_ENV_DIR) {
        if dir.is_empty() {
            return None;
        }
        return Some(PathBuf::from(dir));
    }
    // Shared per-user resolution (HDB-68): `$XDG_CACHE_HOME/hodei-boards`
    // when absolute, else `~/.cache/hodei-boards`; relative XDG values
    // are ignored per spec, and no home means no cache.
    crate::workspace::app_dirs()
        .ok()
        .and_then(|dirs| dirs.cache_app_dir())
}

/// Cache file for one tasks directory, keyed by a hash of its full path.
pub(super) fn task_cache_path(directory: &Path) -> Option<PathBuf> {
    let key = directory.to_str()?;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.bytes().chain(std::iter::once(0xff)) {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    Some(cache_base_dir()?.join(format!("tasks-{hash:016x}-v{CACHE_VERSION}.bin")))
}

/// Where the rebuildable task cache for one tasks directory lives
/// (HDB-422): `Disabled` when an environment switch turns the cache
/// off, `Unavailable` when no cache home can be determined, and
/// `File` with the exact cache path otherwise. Diagnostics
/// (`doctor`) consume this instead of recomputing the location, so
/// the reported file is always the file the reader would use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskCacheLocation {
    /// The cache is disabled by environment (`HODEI_BOARDS_NO_CACHE`
    /// or the hosted multi-principal profile).
    Disabled,
    /// No cache base directory can be determined (no home).
    Unavailable,
    /// The cache file path for the directory.
    File(PathBuf),
}

/// Locates the task cache file for `directory` without touching it.
pub fn task_cache_location(directory: &Path) -> TaskCacheLocation {
    if cache_disabled_by_env() {
        return TaskCacheLocation::Disabled;
    }
    match task_cache_path(directory) {
        Some(path) => TaskCacheLocation::File(path),
        None => TaskCacheLocation::Unavailable,
    }
}

/// Validates the cache file at `path` for `directory` by running the
/// real decoder over its bytes (HDB-422): header, offset table and
/// every entry must decode, exactly as a load would require. The
/// error strings name the failure class only; they never embed file
/// contents. Used by `doctor` to distinguish a damaged cache from a
/// healthy one without duplicating the format.
pub fn validate_task_cache_file(path: &Path, directory: &Path) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|_| "cache file cannot be read".to_string())?;
    let invalid = || "cache file failed validation (bad header, offsets or entries)".to_string();
    let (_header, ranges, _perm) =
        decode_task_cache_header(&bytes, directory).ok_or_else(invalid)?;
    for (start, end) in ranges {
        decode_entry_blob(
            bytes.get(start..end).ok_or_else(invalid)?,
            TaskLoadMode::Full,
        )
        .ok_or_else(invalid)?;
    }
    Ok(())
}

/// Publishes `bytes` as the cache file at `path` via a unique temporary
/// file in the same directory plus an atomic rename.
pub(super) fn write_task_cache_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let directory = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "cache path lacks a parent",
        )
    })?;
    fs::create_dir_all(directory)?;
    let sequence = CACHE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = directory.join(format!(
        ".{}-{}-{sequence}.tmp",
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "cache".to_string()),
        std::process::id()
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&tmp_path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp_path, path)
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_result
}

/// One cached outcome: a parsed task or a file the parser silently skips.
pub(super) enum CacheOutcome {
    Loaded(Task),
    Skip,
}

/// One manifest entry decoded from the cache file.
pub(super) struct CacheEntry {
    pub(super) stamp: FileStamp,
    pub(super) outcome: CacheOutcome,
}

fn push_u32(buf: &mut Vec<u8>, value: u32) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(buf: &mut Vec<u8>, value: u64) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn push_i64(buf: &mut Vec<u8>, value: i64) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn push_str(buf: &mut Vec<u8>, value: &str) {
    push_u32(buf, u32::try_from(value.len()).unwrap_or(u32::MAX));
    buf.extend_from_slice(value.as_bytes());
}

fn push_opt_str(buf: &mut Vec<u8>, value: &Option<String>) {
    match value {
        None => buf.push(0),
        Some(text) => {
            buf.push(1);
            push_str(buf, text);
        }
    }
}

fn push_opt_stamp(buf: &mut Vec<u8>, value: &Option<LifecycleStamp>) {
    match value {
        None => buf.push(0),
        Some(stamp) => {
            buf.push(1);
            push_str(buf, &stamp.at);
            push_str(buf, stamp.origin.as_str());
        }
    }
}

fn push_str_vec(buf: &mut Vec<u8>, values: &[String]) {
    push_u32(buf, values.len() as u32);
    for value in values {
        push_str(buf, value);
    }
}

fn push_checklist(buf: &mut Vec<u8>, items: &[ChecklistItem]) {
    push_u32(buf, items.len() as u32);
    for item in items {
        push_u32(buf, item.index);
        push_str(buf, &item.text);
        buf.push(u8::from(item.checked));
    }
}

/// Encodes every persisted `Task` field in declaration order. `archived`
/// and `file_path` are derived from the directory being read, not stored.
fn encode_cached_task(buf: &mut Vec<u8>, task: &Task) {
    push_str(buf, &task.id);
    push_str(buf, &task.title);
    push_str(buf, &task.status);
    push_str_vec(buf, &task.assignee);
    push_opt_str(buf, &task.reporter);
    push_str(buf, &task.created_date);
    push_opt_str(buf, &task.updated_date);
    push_opt_str(buf, &task.due_date);
    push_opt_stamp(buf, &task.completed_at);
    push_opt_stamp(buf, &task.archived_at);
    push_opt_stamp(buf, &task.restored_at);
    push_str_vec(buf, &task.labels);
    push_opt_str(buf, &task.milestone);
    push_str_vec(buf, &task.dependencies);
    push_str_vec(buf, &task.references);
    push_str_vec(buf, &task.documentation);
    push_str_vec(buf, &task.modified_files);
    push_str(buf, &task.description);
    push_opt_str(buf, &task.implementation_plan);
    push_opt_str(buf, &task.implementation_notes);
    push_opt_str(buf, &task.final_summary);
    push_u32(buf, task.comments.len() as u32);
    for comment in &task.comments {
        push_u32(buf, comment.index);
        push_str(buf, &comment.body);
        push_str(buf, &comment.created_date);
        push_opt_str(buf, &comment.author);
    }
    push_u32(buf, task.questions.len() as u32);
    for question in &task.questions {
        push_u32(buf, question.index);
        push_str(buf, &question.body);
        push_str(buf, &question.created_date);
        push_opt_str(buf, &question.author);
        match &question.answer {
            None => buf.push(0),
            Some(answer) => {
                buf.push(1);
                push_str(buf, &answer.body);
                push_str(buf, &answer.created_date);
                push_opt_str(buf, &answer.author);
            }
        }
        push_opt_str(buf, &question.decision_id);
        push_opt_str(buf, &question.pending_decision_id);
        push_opt_str(buf, &question.promotion_id);
    }
    push_u32(buf, task.question_decision_links.len() as u32);
    for (index, decision_id) in &task.question_decision_links {
        push_u32(buf, *index);
        push_str(buf, decision_id);
    }
    push_checklist(buf, &task.acceptance_criteria_items);
    push_checklist(buf, &task.definition_of_done_items);
    push_opt_str(buf, &task.parent_task_id);
    push_str_vec(buf, &task.subtasks);
    push_opt_str(buf, &task.priority);
    push_opt_str(buf, &task.task_type);
    push_opt_str(buf, &task.project);
    match task.ordinal {
        None => buf.push(0),
        Some(ordinal) => {
            buf.push(1);
            push_i64(buf, ordinal);
        }
    }
    push_opt_str(buf, &task.on_status_change);
    push_u32(buf, task.unknown_fields.len() as u32);
    for (key, value) in &task.unknown_fields {
        push_str(buf, key);
        push_str(buf, value);
    }
    push_str(buf, &task.raw_content);
}

/// Outcome indexes of loaded tasks in `compare_task_ids` order (stable),
/// stored in the cache header so a fully-hot load can materialize tasks
/// in sorted order without re-sorting. Computed only when a cache file is
/// (re)built, never on the hot path.
fn loaded_id_order(outcomes: &[TaskReadOutcome]) -> Vec<u32> {
    fn loaded_id<'a>(outcomes: &'a [TaskReadOutcome], index: u32) -> &'a str {
        match &outcomes[index as usize] {
            TaskReadOutcome::Loaded(task) => &task.id,
            _ => unreachable!("permutation indexes loaded outcomes only"),
        }
    }
    let mut order: Vec<u32> = outcomes
        .iter()
        .enumerate()
        .filter_map(|(index, outcome)| {
            if matches!(outcome, TaskReadOutcome::Loaded(_)) {
                Some(index as u32)
            } else {
                None
            }
        })
        .collect();
    order.sort_by(|&left, &right| {
        compare_task_ids(loaded_id(outcomes, left), loaded_id(outcomes, right))
    });
    order
}

/// Serializes the whole manifest for `directory`: header, one u64 offset
/// per entry blob, then the blobs concatenated. The offset table lets a
/// hot load decode entry ranges in parallel with the same bounded workers
/// as the reader. Returns `None` when the directory path is not valid
/// UTF-8 (the cache then stays unused) or an outcome is an IO error.
pub(super) fn encode_task_cache(
    directory: &Path,
    names: &[String],
    stamps: &[FileStamp],
    outcomes: &[TaskReadOutcome],
) -> Option<Vec<u8>> {
    let directory_text = directory.to_str()?;
    let mut blobs: Vec<Vec<u8>> = Vec::with_capacity(outcomes.len());
    for (index, outcome) in outcomes.iter().enumerate() {
        let mut blob = Vec::new();
        push_str(&mut blob, &names[index]);
        let stamp = &stamps[index];
        push_u64(&mut blob, stamp.size);
        push_i64(&mut blob, stamp.mtime_secs);
        push_u32(&mut blob, stamp.mtime_nanos);
        push_u64(&mut blob, stamp.inode);
        push_u32(&mut blob, stamp.mode);
        match outcome {
            TaskReadOutcome::Loaded(task) => {
                blob.push(1);
                encode_cached_task(&mut blob, task);
            }
            TaskReadOutcome::Skip => blob.push(0),
            TaskReadOutcome::Io(_) => return None,
        }
        blobs.push(blob);
    }
    let perm = loaded_id_order(outcomes);
    let header_len = CACHE_MAGIC.len()
        + 4
        + (4 + directory_text.len())
        + 4
        + blobs.len() * 8
        + 4
        + perm.len() * 4;
    let mut buf = Vec::with_capacity(header_len + blobs.iter().map(Vec::len).sum::<usize>());
    buf.extend_from_slice(CACHE_MAGIC);
    push_u32(&mut buf, CACHE_VERSION);
    push_str(&mut buf, directory_text);
    push_u32(&mut buf, blobs.len() as u32);
    let mut offset = header_len as u64;
    for blob in &blobs {
        push_u64(&mut buf, offset);
        offset += blob.len() as u64;
    }
    push_u32(&mut buf, perm.len() as u32);
    for index in &perm {
        push_u32(&mut buf, *index);
    }
    debug_assert_eq!(buf.len(), header_len);
    for blob in &blobs {
        buf.extend_from_slice(blob);
    }
    Some(buf)
}

/// Bounds-checked cursor over cache bytes. Every read returns `None` on
/// truncation, so a corrupt or partial cache file simply fails to decode
/// and triggers a silent rebuild instead of an error or a panic.
/// Collections grow by pushing (never by trusting a decoded count for a
/// preallocation), which keeps hostile counts bounded by the file size.
struct CacheReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> CacheReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let end = self.pos.checked_add(len)?;
        let slice = self.buf.get(self.pos..end)?;
        self.pos = end;
        Some(slice)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn string(&mut self) -> Option<String> {
        let len = self.u32()? as usize;
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }

    fn opt_string(&mut self) -> Option<Option<String>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(self.string()?)),
            _ => None,
        }
    }

    fn skip_string(&mut self) -> Option<()> {
        let len = self.u32()? as usize;
        self.take(len)?;
        Some(())
    }

    fn skip_opt_string(&mut self) -> Option<()> {
        match self.u8()? {
            0 => Some(()),
            1 => self.skip_string(),
            _ => None,
        }
    }

    fn opt_stamp(&mut self) -> Option<Option<LifecycleStamp>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(LifecycleStamp {
                at: self.string()?,
                origin: LifecycleDateOrigin::parse(&self.string()?),
            })),
            _ => None,
        }
    }

    fn skip_opt_stamp(&mut self) -> Option<()> {
        match self.u8()? {
            0 => Some(()),
            1 => {
                self.skip_string()?;
                self.skip_string()
            }
            _ => None,
        }
    }

    fn skip_string_vec(&mut self) -> Option<()> {
        let count = self.u32()?;
        for _ in 0..count {
            self.skip_string()?;
        }
        Some(())
    }

    fn skip_checklist(&mut self) -> Option<()> {
        let count = self.u32()?;
        for _ in 0..count {
            self.u32()?;
            self.skip_string()?;
            self.u8()?;
        }
        Some(())
    }

    fn string_vec(&mut self) -> Option<Vec<String>> {
        let count = self.u32()?;
        let mut values = Vec::new();
        for _ in 0..count {
            values.push(self.string()?);
        }
        Some(values)
    }

    fn checklist(&mut self) -> Option<Vec<ChecklistItem>> {
        let count = self.u32()?;
        let mut items = Vec::new();
        for _ in 0..count {
            let index = self.u32()?;
            let text = self.string()?;
            let checked = match self.u8()? {
                0 => false,
                1 => true,
                _ => return None,
            };
            items.push(ChecklistItem {
                index,
                text,
                checked,
            });
        }
        Some(items)
    }
}

fn decode_cached_task(reader: &mut CacheReader<'_>) -> Option<Task> {
    let id = reader.string()?;
    let title = reader.string()?;
    let status = reader.string()?;
    let assignee = reader.string_vec()?;
    let reporter = reader.opt_string()?;
    let created_date = reader.string()?;
    let updated_date = reader.opt_string()?;
    let due_date = reader.opt_string()?;
    let completed_at = reader.opt_stamp()?;
    let archived_at = reader.opt_stamp()?;
    let restored_at = reader.opt_stamp()?;
    let labels = reader.string_vec()?;
    let milestone = reader.opt_string()?;
    let dependencies = reader.string_vec()?;
    let references = reader.string_vec()?;
    let documentation = reader.string_vec()?;
    let modified_files = reader.string_vec()?;
    let description = reader.string()?;
    let implementation_plan = reader.opt_string()?;
    let implementation_notes = reader.opt_string()?;
    let final_summary = reader.opt_string()?;
    let comment_count = reader.u32()?;
    let mut comments = Vec::new();
    for _ in 0..comment_count {
        comments.push(crate::structured::TaskComment {
            index: reader.u32()?,
            body: reader.string()?,
            created_date: reader.string()?,
            author: reader.opt_string()?,
        });
    }
    let question_count = reader.u32()?;
    let mut questions = Vec::new();
    for _ in 0..question_count {
        let index = reader.u32()?;
        let body = reader.string()?;
        let created_date = reader.string()?;
        let author = reader.opt_string()?;
        let answer = match reader.u8()? {
            0 => None,
            1 => Some(crate::questions::TaskQuestionMessage {
                body: reader.string()?,
                created_date: reader.string()?,
                author: reader.opt_string()?,
            }),
            _ => return None,
        };
        questions.push(crate::questions::TaskQuestion {
            index,
            body,
            created_date,
            author,
            answer,
            decision_id: reader.opt_string()?,
            pending_decision_id: reader.opt_string()?,
            promotion_id: reader.opt_string()?,
        });
    }
    let link_count = reader.u32()?;
    let mut question_decision_links = BTreeMap::new();
    for _ in 0..link_count {
        let index = reader.u32()?;
        let decision_id = reader.string()?;
        question_decision_links.insert(index, decision_id);
    }
    let acceptance_criteria_items = reader.checklist()?;
    let definition_of_done_items = reader.checklist()?;
    let parent_task_id = reader.opt_string()?;
    let subtasks = reader.string_vec()?;
    let priority = reader.opt_string()?;
    let task_type = reader.opt_string()?;
    let project = reader.opt_string()?;
    let ordinal = match reader.u8()? {
        0 => None,
        1 => Some(reader.i64()?),
        _ => return None,
    };
    let on_status_change = reader.opt_string()?;
    let unknown_count = reader.u32()?;
    let mut unknown_fields = BTreeMap::new();
    for _ in 0..unknown_count {
        let key = reader.string()?;
        let value = reader.string()?;
        unknown_fields.insert(key, value);
    }
    let raw_content = reader.string()?;
    Some(Task {
        id,
        title,
        status,
        assignee,
        reporter,
        created_date,
        updated_date,
        due_date,
        completed_at,
        archived_at,
        restored_at,
        labels,
        milestone,
        dependencies,
        references,
        documentation,
        modified_files,
        description,
        implementation_plan,
        implementation_notes,
        final_summary,
        comments,
        questions,
        question_decision_links,
        acceptance_criteria_items,
        definition_of_done_items,
        parent_task_id,
        subtasks,
        priority,
        task_type,
        project,
        ordinal,
        on_status_change,
        unknown_fields,
        archived: false,
        file_path: None,
        origin: super::TaskOrigin::Local,
        raw_content,
    })
}

/// Drops every field the task-view renderers never read for *other*
/// tasks (relations and the dependency graph use only identity, title,
/// status, dependencies and parent links). The viewed task itself is
/// re-parsed in full by the caller, so its render is unaffected.
pub(super) fn strip_to_view_light(task: &mut Task) {
    task.assignee.clear();
    task.reporter = None;
    task.created_date.clear();
    task.updated_date = None;
    task.due_date = None;
    task.completed_at = None;
    task.archived_at = None;
    task.restored_at = None;
    task.labels.clear();
    task.milestone = None;
    task.references.clear();
    task.documentation.clear();
    task.modified_files.clear();
    task.description.clear();
    task.implementation_plan = None;
    task.implementation_notes = None;
    task.final_summary = None;
    task.comments.clear();
    task.questions.clear();
    task.question_decision_links.clear();
    task.acceptance_criteria_items.clear();
    task.definition_of_done_items.clear();
    task.priority = None;
    task.task_type = None;
    task.project = None;
    task.ordinal = None;
    task.on_status_change = None;
    task.unknown_fields.clear();
    task.raw_content.clear();
}

/// Drops every field a board/history card never reads (HDB-359),
/// keeping identity, title, status, assignee, labels, milestone,
/// lifecycle stamps, checklist items, priority, ordinal, origin and
/// the file path. The milestone scalar stays since HDB-361: the
/// history milestone filter reads it on the card-light path, and a
/// frontmatter scalar costs no body retention. The
/// counterpart of [`decode_cached_task_card`] on the direct-parse
/// path: both produce the same card keys, and neither retains a body.
/// A card-light task must never be rendered as a full task; the
/// detail read re-parses the document in full.
pub(super) fn strip_to_card_light(task: &mut Task) {
    task.reporter = None;
    task.created_date.clear();
    task.updated_date = None;
    task.due_date = None;
    task.dependencies.clear();
    task.references.clear();
    task.documentation.clear();
    task.modified_files.clear();
    task.description.clear();
    task.implementation_plan = None;
    task.implementation_notes = None;
    task.final_summary = None;
    task.comments.clear();
    task.questions.clear();
    task.question_decision_links.clear();
    task.parent_task_id = None;
    task.subtasks.clear();
    task.task_type = None;
    task.project = None;
    task.on_status_change = None;
    task.unknown_fields.clear();
    task.raw_content.clear();
}

/// Card-light counterpart of [`decode_cached_task`] (HDB-359): walks
/// the same field order but only materializes the fields a board or
/// history card reads — identity, title, status, assignee, labels,
/// milestone (HDB-361, kept for the history milestone filter),
/// lifecycle stamps, checklist items, priority and ordinal — skipping
/// every body and relation field by length without allocating (the
/// loader stamps `origin` after decode). The
/// result pairs with [`strip_to_card_light`], which enforces the same
/// field set on the direct-parse path, so both paths serve identical
/// card keys.
fn decode_cached_task_card(reader: &mut CacheReader<'_>) -> Option<Task> {
    let id = reader.string()?;
    let title = reader.string()?;
    let status = reader.string()?;
    let assignee = reader.string_vec()?;
    reader.skip_opt_string()?;
    reader.skip_string()?;
    reader.skip_opt_string()?;
    reader.skip_opt_string()?;
    let completed_at = reader.opt_stamp()?;
    let archived_at = reader.opt_stamp()?;
    let restored_at = reader.opt_stamp()?;
    let labels = reader.string_vec()?;
    let milestone = reader.opt_string()?;
    reader.skip_string_vec()?;
    reader.skip_string_vec()?;
    reader.skip_string_vec()?;
    reader.skip_string_vec()?;
    reader.skip_string()?;
    reader.skip_opt_string()?;
    reader.skip_opt_string()?;
    reader.skip_opt_string()?;
    let comment_count = reader.u32()?;
    for _ in 0..comment_count {
        reader.u32()?;
        reader.skip_string()?;
        reader.skip_string()?;
        reader.skip_opt_string()?;
    }
    let question_count = reader.u32()?;
    for _ in 0..question_count {
        reader.u32()?;
        reader.skip_string()?;
        reader.skip_string()?;
        reader.skip_opt_string()?;
        match reader.u8()? {
            0 => {}
            1 => {
                reader.skip_string()?;
                reader.skip_string()?;
                reader.skip_opt_string()?;
            }
            _ => return None,
        }
        reader.skip_opt_string()?;
        reader.skip_opt_string()?;
        reader.skip_opt_string()?;
    }
    let link_count = reader.u32()?;
    for _ in 0..link_count {
        reader.u32()?;
        reader.skip_string()?;
    }
    let acceptance_criteria_items = reader.checklist()?;
    let definition_of_done_items = reader.checklist()?;
    reader.skip_opt_string()?;
    reader.skip_string_vec()?;
    let priority = reader.opt_string()?;
    reader.skip_opt_string()?;
    reader.skip_opt_string()?;
    let ordinal = match reader.u8()? {
        0 => None,
        1 => Some(reader.i64()?),
        _ => return None,
    };
    reader.skip_opt_string()?;
    let unknown_count = reader.u32()?;
    for _ in 0..unknown_count {
        reader.skip_string()?;
        reader.skip_string()?;
    }
    reader.skip_string()?;
    Some(Task {
        id,
        title,
        status,
        assignee,
        completed_at,
        archived_at,
        restored_at,
        labels,
        milestone,
        acceptance_criteria_items,
        definition_of_done_items,
        priority,
        ordinal,
        ..Task::default()
    })
}

/// Light counterpart of [`decode_cached_task`]: walks the same field order
/// but only materializes the fields [`strip_to_view_light`] keeps, skipping
/// the rest by length without allocating.
fn decode_cached_task_light(reader: &mut CacheReader<'_>) -> Option<Task> {
    let id = reader.string()?;
    let title = reader.string()?;
    let status = reader.string()?;
    reader.skip_string_vec()?;
    reader.skip_opt_string()?;
    reader.skip_string()?;
    reader.skip_opt_string()?;
    reader.skip_opt_string()?;
    reader.skip_opt_stamp()?;
    reader.skip_opt_stamp()?;
    reader.skip_opt_stamp()?;
    reader.skip_string_vec()?;
    reader.skip_opt_string()?;
    let dependencies = reader.string_vec()?;
    reader.skip_string_vec()?;
    reader.skip_string_vec()?;
    reader.skip_string_vec()?;
    reader.skip_string()?;
    reader.skip_opt_string()?;
    reader.skip_opt_string()?;
    reader.skip_opt_string()?;
    let comment_count = reader.u32()?;
    for _ in 0..comment_count {
        reader.u32()?;
        reader.skip_string()?;
        reader.skip_string()?;
        reader.skip_opt_string()?;
    }
    let question_count = reader.u32()?;
    for _ in 0..question_count {
        reader.u32()?;
        reader.skip_string()?;
        reader.skip_string()?;
        reader.skip_opt_string()?;
        match reader.u8()? {
            0 => {}
            1 => {
                reader.skip_string()?;
                reader.skip_string()?;
                reader.skip_opt_string()?;
            }
            _ => return None,
        }
        reader.skip_opt_string()?;
        reader.skip_opt_string()?;
        reader.skip_opt_string()?;
    }
    let link_count = reader.u32()?;
    for _ in 0..link_count {
        reader.u32()?;
        reader.skip_string()?;
    }
    reader.skip_checklist()?;
    reader.skip_checklist()?;
    let parent_task_id = reader.opt_string()?;
    let subtasks = reader.string_vec()?;
    reader.skip_opt_string()?;
    reader.skip_opt_string()?;
    reader.skip_opt_string()?;
    match reader.u8()? {
        0 => {}
        1 => {
            reader.i64()?;
        }
        _ => return None,
    }
    reader.skip_opt_string()?;
    let unknown_count = reader.u32()?;
    for _ in 0..unknown_count {
        reader.skip_string()?;
        reader.skip_string()?;
    }
    reader.skip_string()?;
    Some(Task {
        id,
        title,
        status,
        dependencies,
        parent_task_id,
        subtasks,
        ..Task::default()
    })
}

/// Decodes one entry blob, requiring exact consumption of the slice.
fn decode_entry_blob(bytes: &[u8], mode: TaskLoadMode) -> Option<(String, CacheEntry)> {
    let mut reader = CacheReader::new(bytes);
    let name = reader.string()?;
    let stamp = FileStamp {
        size: reader.u64()?,
        mtime_secs: reader.i64()?,
        mtime_nanos: reader.u32()?,
        inode: reader.u64()?,
        mode: reader.u32()?,
    };
    let outcome = match reader.u8()? {
        0 => CacheOutcome::Skip,
        1 => CacheOutcome::Loaded(match mode {
            TaskLoadMode::Full => decode_cached_task(&mut reader)?,
            TaskLoadMode::ViewLight => decode_cached_task_light(&mut reader)?,
            TaskLoadMode::CardLight => decode_cached_task_card(&mut reader)?,
        }),
        _ => return None,
    };
    if reader.pos != bytes.len() {
        return None;
    }
    Some((name, CacheEntry { stamp, outcome }))
}

/// Validated cache header: entry count in file order.
pub(super) struct CacheHeader {
    pub(super) count: usize,
}

/// Decodes a cache file for `directory`. Any inconsistency (bad magic or
/// version, foreign directory, broken offset table, truncation, trailing
/// bytes) yields `None`. Entries come back in file order, which the
/// encoder writes sorted by file name.
#[cfg(test)]
pub(super) fn decode_task_cache(
    bytes: &[u8],
    directory: &Path,
) -> Option<(CacheHeader, Vec<(String, CacheEntry)>, Vec<u32>)> {
    let (header, ranges, perm) = decode_task_cache_header(bytes, directory)?;
    let mut entries = Vec::new();
    for (start, end) in ranges {
        entries.push(decode_entry_blob(
            bytes.get(start..end)?,
            TaskLoadMode::Full,
        )?);
    }
    Some((header, entries, perm))
}

fn decode_task_cache_header(
    bytes: &[u8],
    directory: &Path,
) -> Option<(CacheHeader, Vec<(usize, usize)>, Vec<u32>)> {
    let mut reader = CacheReader::new(bytes);
    if reader.take(CACHE_MAGIC.len())? != CACHE_MAGIC.as_slice() {
        return None;
    }
    if reader.u32()? != CACHE_VERSION {
        return None;
    }
    if reader.string()? != directory.to_str()? {
        return None;
    }
    let count = reader.u32()? as usize;
    // Each offset needs 8 bytes, so an oversized count fails here instead
    // of preallocating from an untrusted value.
    if count > reader.buf.len() / 8 {
        return None;
    }
    let mut offsets = Vec::with_capacity(count);
    for _ in 0..count {
        offsets.push(reader.u64()?);
    }
    let perm_count = reader.u32()? as usize;
    if perm_count > count {
        return None;
    }
    let mut perm = Vec::with_capacity(perm_count);
    for _ in 0..perm_count {
        perm.push(reader.u32()?);
    }
    let header_end = reader.pos as u64;
    if count == 0 {
        if reader.pos != bytes.len() {
            return None;
        }
        return Some((CacheHeader { count }, Vec::new(), perm));
    }
    if offsets[0] != header_end {
        return None;
    }
    let mut ranges = Vec::with_capacity(count);
    for index in 0..count {
        let start_u64 = offsets[index];
        let end_u64 = if index + 1 < count {
            offsets[index + 1]
        } else {
            bytes.len() as u64
        };
        if start_u64 >= end_u64 || end_u64 > bytes.len() as u64 {
            return None;
        }
        ranges.push((start_u64 as usize, end_u64 as usize));
    }
    Some((CacheHeader { count }, ranges, perm))
}

/// Loads and decodes the cache file, fanning large entry sets out to the
/// same bounded workers as the parallel reader (at most 8, affinity
/// aware). Ranges stay in file order, so the merged entries do too.
pub(super) fn load_task_cache(
    path: &Path,
    directory: &Path,
    mode: TaskLoadMode,
) -> Option<(Vec<(String, CacheEntry)>, Vec<u32>)> {
    let bytes = fs::read(path).ok()?;
    let (header, ranges, perm) = decode_task_cache_header(&bytes, directory)?;
    const MAX_WORKERS: usize = 8;
    const PARALLEL_MIN_ENTRIES: usize = 64;
    let workers = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1)
        .min(MAX_WORKERS);
    if workers <= 1 || header.count < PARALLEL_MIN_ENTRIES {
        let mut entries = Vec::new();
        for (start, end) in &ranges {
            entries.push(decode_entry_blob(bytes.get(*start..*end)?, mode)?);
        }
        return Some((entries, perm));
    }
    let chunk_size = ranges.len().div_ceil(workers);
    let bytes_slice: &[u8] = &bytes;
    let parts: Vec<Option<Vec<(String, CacheEntry)>>> = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for chunk in ranges.chunks(chunk_size) {
            let bytes_arg = bytes_slice;
            handles.push(scope.spawn(move || {
                let mut part = Vec::new();
                for &(start, end) in chunk {
                    part.push(decode_entry_blob(bytes_arg.get(start..end)?, mode)?);
                }
                Some(part)
            }));
        }
        handles
            .into_iter()
            .map(|handle| handle.join().expect("task cache decoder panicked"))
            .collect()
    });
    let mut entries = Vec::with_capacity(header.count);
    for part in parts {
        entries.extend(part?);
    }
    Some((entries, perm))
}

/// Stats every entry (aligned with `entries`); large sets fan out to the
/// same bounded workers as the parallel reader (at most 8, affinity aware).
pub(super) fn stat_entries(entries: &[PathBuf]) -> Vec<Option<FileStamp>> {
    const MAX_WORKERS: usize = 8;
    const PARALLEL_MIN_ENTRIES: usize = 64;
    let workers = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1)
        .min(MAX_WORKERS);
    if workers <= 1 || entries.len() < PARALLEL_MIN_ENTRIES {
        return entries.iter().map(|path| stamp_of(path)).collect();
    }
    let chunk_size = entries.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let handles: Vec<_> = entries
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || chunk.iter().map(|path| stamp_of(path)).collect::<Vec<_>>())
            })
            .collect();
        let mut stamps = Vec::with_capacity(entries.len());
        for handle in handles {
            let mut part = handle.join().expect("task stat worker panicked");
            stamps.append(&mut part);
        }
        stamps
    })
}

/// Checks a stored ID permutation against resolved outcomes: it must name
/// every loaded outcome exactly once and nothing else.
pub(super) fn perm_is_valid(outcomes: &[TaskReadOutcome], perm: &[u32]) -> bool {
    let loaded = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, TaskReadOutcome::Loaded(_)))
        .count();
    if perm.len() != loaded {
        return false;
    }
    let mut seen = vec![false; outcomes.len()];
    perm.iter().all(|&index| {
        let index = index as usize;
        index < outcomes.len()
            && !seen[index]
            && matches!(outcomes[index], TaskReadOutcome::Loaded(_))
            && {
                seen[index] = true;
                true
            }
    })
}
