//! Backlog.md task Markdown reading and normalized task model.
//!
//! # Layering (HDB-153)
//!
//! - `identity` — prefix, numeric-body, equality, canonicalization,
//!   resolution and oracle ordering of task IDs.
//! - `frontmatter` — frontmatter scalar/flow/block decoding.
//! - `parse` — date/priority normalization and `parse_task`, which
//!   assembles the normalized model (unknown fields preserved on it).
//! - `serialize` — the rebuildable on-disk cache bytes: the only
//!   writing in this family. The preserving Markdown writer stays in
//!   `crate::mutate` and consumes this module through `parse_task`.
//!
//! This facade keeps the public model (`Task`, `TaskError`,
//! `ChecklistItem`), the directory-loading coordination (direct read,
//! cache resolution, perf timing) and the readiness/sort projections.
//! The private submodules are an implementation detail: every public
//! name keeps its `crate::task::` path through the re-exports below.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

use crate::config::BacklogConfig;
use crate::project::ProjectContext;

mod frontmatter;
mod identity;
mod parse;
mod serialize;

#[cfg(test)]
mod tests;

pub use identity::{
    canonical_task_id, compare_task_ids, extract_any_prefix, fallback_id_norm, numeric_body_key,
    resolve_task, resolve_task_for_view, task_ids_equal,
};
pub use parse::{normalize_due_date, parse_task};
pub use serialize::{task_cache_location, validate_task_cache_file, TaskCacheLocation};

pub(crate) use parse::normalize_due_date_value;

use identity::sort_tasks_by_id;
use serialize::{
    encode_task_cache, load_task_cache, perm_is_valid, stat_entries, strip_to_card_light,
    strip_to_view_light, task_cache_path, write_task_cache_atomic, CacheEntry, CacheOutcome,
    FileStamp, CACHE_MIN_ENTRIES,
};

/// Typed task reading failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskError {
    /// The task frontmatter opening line is not a YAML header.
    Frontmatter {
        /// Task file path.
        path: String,
        /// Explanation of the rejected opening.
        message: String,
    },
    /// A dependency entry is a mapping or nested list.
    Dependencies {
        /// Task ID or placeholder.
        task_id: String,
        /// Entry index when known.
        entry_index: Option<usize>,
    },
    /// The managed Questions & answers section is malformed.
    Questions {
        /// Explanation of the rejected section.
        message: String,
    },
    /// A filesystem operation failed while reading tasks.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system error message.
        message: String,
    },
}

impl fmt::Display for TaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Frontmatter { path, message } => {
                write!(f, "Failed to parse task {path}: {message}")
            }
            Self::Dependencies {
                task_id,
                entry_index,
            } => {
                let location = match entry_index {
                    Some(index) => format!("entry {}", index + 1),
                    None => "the field".to_string(),
                };
                write!(
                    f,
                    "Invalid dependencies in task {}: {} contains a mapping or nested list. Use a list of task IDs in the task Markdown.",
                    if task_id.is_empty() { "(missing id)" } else { task_id.as_str() },
                    location
                )
            }
            Self::Questions { message } => write!(f, "Invalid task questions: {message}"),
            Self::Io { path, message } => write!(f, "Cannot read {path}: {message}"),
        }
    }
}

impl std::error::Error for TaskError {}

/// A parsed checklist item (acceptance criterion or Definition of Done item).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecklistItem {
    /// 1-based display index.
    pub index: u32,
    /// Criterion text.
    pub text: String,
    /// Whether the item is checked.
    pub checked: bool,
}

/// Provenance of a recorded lifecycle date.
///
/// A lifecycle stamp is only ever created by a writer that observed the
/// transition itself. There is no per-task transition diary in the corpus,
/// so no writer currently derives a stamp from one; the `journal` origin
/// is reserved for a future derivation that can point at dated evidence.
/// Absence of a stamp (`None`) is the `Unknown` case: the transition
/// happened (or not) without reliable dated evidence, and no date is
/// ever synthesized from `updated_date` or a file modification time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LifecycleDateOrigin {
    /// Recorded by the shared write path that performed the transition.
    #[default]
    SharedWrite,
    /// Derived from dated diary or journal evidence of the transition.
    Journal,
}

impl LifecycleDateOrigin {
    /// Stable stored spelling of this origin.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SharedWrite => "shared-write",
            Self::Journal => "journal",
        }
    }

    /// Parses a stored origin spelling; unknown spellings fall back to
    /// [`Self::SharedWrite`], the only origin a document writer can claim
    /// without dated journal evidence.
    #[must_use]
    pub fn parse(value: &str) -> Self {
        match value.trim() {
            "journal" => Self::Journal,
            _ => Self::SharedWrite,
        }
    }
}

/// One reliably dated lifecycle transition: the instant it happened and
/// where that knowledge comes from. The instant is stored as written by
/// the stamping writer (UTC, second precision); deriving a calendar day
/// in the project's timezone is the reader's job, never the stamp's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleStamp {
    /// Instant of the transition, as recorded (for example
    /// `2026-01-01T00:00:00Z`).
    pub at: String,
    /// Provenance of the recorded instant.
    pub origin: LifecycleDateOrigin,
}

impl LifecycleStamp {
    /// Builds a stamp recorded by the shared write path at `at`.
    #[must_use]
    pub fn shared_write(at: &str) -> Self {
        Self {
            at: at.to_string(),
            origin: LifecycleDateOrigin::SharedWrite,
        }
    }
}

/// The stamp that dates a task in the history view: the archive stamp
/// while the task is archived, otherwise its completion stamp. `None`
/// is `Unknown` (no reliable dated evidence); callers sort unknown
/// stamps last with a stable identity tiebreak.
#[must_use]
pub fn history_stamp(task: &Task) -> Option<&LifecycleStamp> {
    if task.archived {
        task.archived_at.as_ref()
    } else {
        task.completed_at.as_ref()
    }
}

/// Applies the completion lifecycle rule to `task` after its status was
/// reassigned from `previous_status`: entering the configured terminal
/// status stamps the completion, leaving it clears the stamp, and any
/// other edit preserves the existing stamp untouched. The stamp is only
/// ever written here (and by the archive/restore and creation writers);
/// a plain edit never moves it, because `updated_date` is not a
/// completion date.
pub fn apply_completion_transition(
    task: &mut Task,
    previous_status: &str,
    config: &BacklogConfig,
    at: &str,
) {
    let was_terminal = is_terminal_status(previous_status, config);
    let is_terminal = is_terminal_status(&task.status, config);
    if is_terminal && !was_terminal {
        task.completed_at = Some(LifecycleStamp::shared_write(at));
    } else if was_terminal && !is_terminal {
        task.completed_at = None;
    }
}

/// Directory a task was loaded from.
///
/// The `archived` flag alone cannot tell `archive/tasks` from the
/// legacy `completed/` directory apart: both load as archived. The
/// origin keeps them distinct so consumers that build row identity
/// (the board/history card cursor anchor, its sort tiebreak and its
/// snapshot revision) never fuse two different files that happen to
/// share a task id and a file name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaskOrigin {
    /// The active `tasks/` directory.
    #[default]
    Local,
    /// The `archive/tasks/` directory.
    Archive,
    /// The legacy `completed/` directory.
    Legacy,
}

impl TaskOrigin {
    /// Stable label used in cursor anchors and snapshot revisions.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Archive => "archive",
            Self::Legacy => "legacy",
        }
    }

    /// Whether tasks loaded from this origin read as archived.
    #[must_use]
    pub fn is_archived(self) -> bool {
        !matches!(self, Self::Local)
    }
}

/// A task read from the local working copy.
#[derive(Debug, Clone, Default)]
pub struct Task {
    /// Task identifier (for example TASK-1).
    pub id: String,
    /// Task title.
    pub title: String,
    /// Task status as written in frontmatter.
    pub status: String,
    /// Assignees without a leading @ added.
    pub assignee: Vec<String>,
    /// Optional reporter.
    pub reporter: Option<String>,
    /// Normalized creation date.
    pub created_date: String,
    /// Normalized update date.
    pub updated_date: Option<String>,
    /// Normalized due date.
    pub due_date: Option<String>,
    /// Reliable stamp of the current completion, when the shared write
    /// path observed the transition into the terminal status. `None`
    /// (absent in older documents) means unknown, never a guessed date.
    pub completed_at: Option<LifecycleStamp>,
    /// Reliable stamp of the latest archiving, when observed by the
    /// shared write path. `None` means unknown.
    pub archived_at: Option<LifecycleStamp>,
    /// Reliable stamp of the latest restoration from the archive, when
    /// observed by the shared write path. `None` means unknown.
    pub restored_at: Option<LifecycleStamp>,
    /// Labels.
    pub labels: Vec<String>,
    /// Milestone identifier or title.
    pub milestone: Option<String>,
    /// Direct dependency IDs.
    pub dependencies: Vec<String>,
    /// Reference URLs or paths.
    pub references: Vec<String>,
    /// Linked documentation entries.
    pub documentation: Vec<String>,
    /// Modified files recorded on the task.
    pub modified_files: Vec<String>,
    /// Description body.
    pub description: String,
    /// Implementation plan body.
    pub implementation_plan: Option<String>,
    /// Implementation notes body.
    pub implementation_notes: Option<String>,
    /// Final summary body.
    pub final_summary: Option<String>,
    /// Parsed task comments from the managed Comments section.
    pub comments: Vec<crate::structured::TaskComment>,
    /// Parsed task questions and answers from the managed section.
    pub questions: Vec<crate::questions::TaskQuestion>,
    /// Decision IDs linked to their questions after validating the current record.
    pub question_decision_links: BTreeMap<u32, String>,
    /// Acceptance criteria checklist.
    pub acceptance_criteria_items: Vec<ChecklistItem>,
    /// Definition of Done checklist.
    pub definition_of_done_items: Vec<ChecklistItem>,
    /// Parent task ID.
    pub parent_task_id: Option<String>,
    /// Subtask IDs.
    pub subtasks: Vec<String>,
    /// Normalized priority value.
    pub priority: Option<String>,
    /// Task type value.
    pub task_type: Option<String>,
    /// Project name.
    pub project: Option<String>,
    /// Ordering ordinal.
    pub ordinal: Option<i64>,
    /// Status-change hook configured on the task.
    pub on_status_change: Option<String>,
    /// Unknown frontmatter fields preserved as raw scalar values.
    pub unknown_fields: BTreeMap<String, String>,
    /// Skips status handling when true.
    pub archived: bool,
    /// Absolute path to the task file when loaded from disk.
    pub file_path: Option<PathBuf>,
    /// Directory this task was loaded from, stamped by the directory
    /// loaders (never by parsing): `Local` for a task no loader has
    /// placed yet. `archived` derives from it at load time.
    pub origin: TaskOrigin,
    /// Raw Markdown body without frontmatter.
    pub raw_content: String,
}

/// Env-gated phase timing for the HDB-21 performance report. Disabled by
/// default: with `HDB21_TIMING` unset (or `0`) no timer runs and no output is
/// produced, so the shipped binary behaves exactly as before.
static PERF_TIMING: OnceLock<bool> = OnceLock::new();
static PERF_READ_NS: AtomicU64 = AtomicU64::new(0);
static PERF_PARSE_NS: AtomicU64 = AtomicU64::new(0);
static PERF_CACHE_NS: AtomicU64 = AtomicU64::new(0);

/// Whether diagnostic phase timing (`HDB21_TIMING=1`) is enabled.
#[must_use]
pub fn perf_timing_enabled() -> bool {
    *PERF_TIMING.get_or_init(|| {
        std::env::var("HDB21_TIMING").is_ok_and(|value| value != "0" && !value.is_empty())
    })
}

/// Accumulated `(read_ms, parse_ms, cache_ms)` of task directory loads in
/// this process. `cache_ms` is wall time spent resolving entries against
/// the rebuildable on-disk task cache (hits, incremental reparse and
/// manifest rewrite); stat validation and decoding may overlap it.
#[must_use]
pub fn perf_load_split_ms() -> (f64, f64, f64) {
    (
        PERF_READ_NS.load(Ordering::Relaxed) as f64 / 1e6,
        PERF_PARSE_NS.load(Ordering::Relaxed) as f64 / 1e6,
        PERF_CACHE_NS.load(Ordering::Relaxed) as f64 / 1e6,
    )
}

fn perf_add(slot: &AtomicU64, start: Instant) {
    slot.fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
}

/// Outcome of reading one task file, aligned with the sorted entry order.
enum TaskReadOutcome {
    Loaded(Task),
    /// Parse failure the sequential reader silently skips.
    Skip,
    Io(TaskError),
}

fn read_one_task(path: &Path) -> TaskReadOutcome {
    let timing = perf_timing_enabled();
    let read_start = timing.then(Instant::now);
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) => {
            if let Some(start) = read_start {
                perf_add(&PERF_READ_NS, start);
            }
            return TaskReadOutcome::Io(TaskError::Io {
                path: path.display().to_string(),
                message: error.to_string(),
            });
        }
    };
    if let Some(start) = read_start {
        perf_add(&PERF_READ_NS, start);
    }
    let parse_start = timing.then(Instant::now);
    let parsed = parse_task(&content, Some(path));
    if let Some(start) = parse_start {
        perf_add(&PERF_PARSE_NS, start);
    }
    match parsed {
        Ok(task) => TaskReadOutcome::Loaded(task),
        Err(TaskError::Io { .. }) => TaskReadOutcome::Io(TaskError::Io {
            path: path.display().to_string(),
            message: "failed to read task".to_string(),
        }),
        Err(_) => TaskReadOutcome::Skip,
    }
}

/// Reads every entry, preserving sorted order. Large directories fan out to
/// scoped workers capped at 8 and at the affinity-aware parallelism of the
/// process (so a 4-CPU pin yields at most 4 workers); small directories stay
/// sequential. Worker count never changes results: chunks are contiguous
/// slices of the sorted entries and outcomes are merged in entry order.
fn read_task_entries(entries: &[PathBuf]) -> Vec<TaskReadOutcome> {
    const MAX_WORKERS: usize = 8;
    const PARALLEL_MIN_ENTRIES: usize = 64;
    let workers = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1)
        .min(MAX_WORKERS);
    if workers <= 1 || entries.len() < PARALLEL_MIN_ENTRIES {
        return entries.iter().map(|path| read_one_task(path)).collect();
    }
    let chunk_size = entries.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let handles: Vec<_> = entries
            .chunks(chunk_size)
            .map(|chunk| {
                scope.spawn(move || {
                    chunk
                        .iter()
                        .map(|path| read_one_task(path))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut outcomes = Vec::with_capacity(entries.len());
        for handle in handles {
            let mut part = handle.join().expect("task reader worker panicked");
            outcomes.append(&mut part);
        }
        outcomes
    })
}

/// Projection depth of one directory load (HDB-359 generalizes the
/// former boolean light flag so card reads can keep their own field
/// set through the same cache machinery instead of a second loader).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskLoadMode {
    /// Full documents, as [`load_tasks`] serves.
    Full,
    /// Relation fields only ([`strip_to_view_light`]).
    ViewLight,
    /// Card fields only ([`strip_to_card_light`]): identity, title,
    /// status, assignee, labels, lifecycle stamps, checklists,
    /// priority and ordinal. Bodies never survive this mode.
    CardLight,
}

/// Measured cost of one counted directory load (HDB-359, AC2).
///
/// `entries_scanned` is the light-key scan: every Markdown entry in
/// the directory, whether served from the rebuildable cache or not.
/// `markdown_opens` counts files actually opened and parsed during
/// the load — cache misses on the resolved path, every entry on the
/// direct path (small directories below `CACHE_MIN_ENTRIES`, a cold
/// or absent cache, and with `HODEI_BOARDS_HOSTED_MODE` — on-disk
/// cache disabled). `cache_hits` counts entries served from the cache
/// without opening their Markdown. Separating the three is what lets
/// a card page prove its enrichment grows with the page, not with
/// the corpus: key scans may touch every entry's stamp and cached
/// bytes, but Markdown opens must not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TaskCardLoadStats {
    /// Directory entries examined by the load.
    pub entries_scanned: usize,
    /// Markdown files opened and parsed by the load.
    pub markdown_opens: usize,
    /// Entries served from the rebuildable cache (no Markdown open).
    pub cache_hits: usize,
}

impl TaskCardLoadStats {
    /// Adds another load's measured cost into this one (a history
    /// page spanning the active and archived directories sums both).
    pub fn absorb(&mut self, other: TaskCardLoadStats) {
        self.entries_scanned += other.entries_scanned;
        self.markdown_opens += other.markdown_opens;
        self.cache_hits += other.cache_hits;
    }
}

fn read_task_dir(directory: &Path, origin: TaskOrigin) -> Result<Vec<Task>, TaskError> {
    read_task_dir_inner(directory, origin, TaskLoadMode::Full)
}

fn read_task_dir_inner(
    directory: &Path,
    origin: TaskOrigin,
    mode: TaskLoadMode,
) -> Result<Vec<Task>, TaskError> {
    Ok(read_task_dir_counted(directory, origin, mode)?.0)
}

fn read_task_dir_counted(
    directory: &Path,
    origin: TaskOrigin,
    mode: TaskLoadMode,
) -> Result<(Vec<Task>, TaskCardLoadStats), TaskError> {
    if !directory.is_dir() {
        return Ok((Vec::new(), TaskCardLoadStats::default()));
    }
    // Large directories go through the rebuildable on-disk cache so a hot
    // invocation validates stamps and decodes instead of reading and
    // parsing every Markdown file again. Small directories keep the direct
    // read: they are already fast and need no cache file. Cache decoding
    // depends only on the directory path, so it starts before the listing
    // and overlaps it; small directories simply discard the result.
    let cache_path = task_cache_path(directory);
    std::thread::scope(
        |scope| -> Result<(Vec<Task>, TaskCardLoadStats), TaskError> {
            let decode_handle = cache_path.as_ref().map(|cache_path| {
                scope.spawn(move || load_task_cache(cache_path, directory, mode))
            });
            let mut entries: Vec<PathBuf> = fs::read_dir(directory)
                .map_err(|error| TaskError::Io {
                    path: directory.display().to_string(),
                    message: error.to_string(),
                })?
                .filter_map(Result::ok)
                .map(|entry| entry.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
                .collect();
            // Every entry shares this directory, so ordering by file name is
            // the same order as ordering by full path, with shorter compares.
            entries.sort_by(|left, right| left.file_name().cmp(&right.file_name()));
            let direct = |entries: &[PathBuf]| {
                let mut outcomes = read_task_entries(entries);
                apply_load_mode_strip(&mut outcomes, mode);
                let stats = TaskCardLoadStats {
                    entries_scanned: entries.len(),
                    // The direct path opens and parses every entry.
                    markdown_opens: entries.len(),
                    cache_hits: 0,
                };
                assemble_task_outcomes(outcomes, origin).map(|tasks| (tasks, stats))
            };
            if entries.len() < CACHE_MIN_ENTRIES {
                return direct(&entries);
            }
            let Some(cache_path) = cache_path.as_ref() else {
                return direct(&entries);
            };
            let stamps = stat_entries(&entries);
            let cached_entries = decode_handle
                .map(|handle| handle.join().expect("task cache decoder panicked"))
                .flatten();
            read_task_dir_resolved(
                directory,
                origin,
                &entries,
                cache_path,
                mode,
                stamps,
                cached_entries,
            )
        },
    )
}

fn strip_outcomes(outcomes: &mut [TaskReadOutcome], mode: TaskLoadMode) {
    for outcome in outcomes {
        if let TaskReadOutcome::Loaded(task) = outcome {
            match mode {
                TaskLoadMode::Full => {}
                TaskLoadMode::ViewLight => strip_to_view_light(task),
                TaskLoadMode::CardLight => strip_to_card_light(task),
            }
        }
    }
}

fn apply_load_mode_strip(outcomes: &mut [TaskReadOutcome], mode: TaskLoadMode) {
    if mode != TaskLoadMode::Full {
        strip_outcomes(outcomes, mode);
    }
}

fn assemble_task_outcomes(
    outcomes: Vec<TaskReadOutcome>,
    origin: TaskOrigin,
) -> Result<Vec<Task>, TaskError> {
    let mut tasks = Vec::new();
    for outcome in outcomes {
        match outcome {
            TaskReadOutcome::Loaded(mut task) => {
                task.archived = origin.is_archived();
                task.origin = origin;
                tasks.push(task);
            }
            TaskReadOutcome::Skip => {}
            TaskReadOutcome::Io(error) => return Err(error),
        }
    }
    sort_tasks_by_id(&mut tasks);
    Ok(tasks)
}

/// Loads active tasks from the project's tasks directory.
pub fn load_tasks(project: &ProjectContext) -> Result<Vec<Task>, TaskError> {
    read_task_dir(&project.tasks_dir(), TaskOrigin::Local)
}

/// Loads archived tasks from archive/tasks and legacy completed directories.
pub fn load_archived_tasks(project: &ProjectContext) -> Result<Vec<Task>, TaskError> {
    let mut tasks = read_task_dir(&project.archived_tasks_dir(), TaskOrigin::Archive)?;
    let legacy = project.backlog_path.join("completed");
    tasks.extend(read_task_dir(&legacy, TaskOrigin::Legacy)?);
    Ok(tasks)
}

/// Loads all tasks visible for lookup (active first, then archived).
pub fn load_all_tasks(project: &ProjectContext) -> Result<Vec<Task>, TaskError> {
    let mut tasks = load_tasks(project)?;
    tasks.extend(load_archived_tasks(project)?);
    Ok(tasks)
}

/// Loads tasks stripped to the fields task-view relations read for tasks
/// other than the viewed one (see `strip_to_view_light`). Ordering and
/// errors match [`load_all_tasks`]; the caller re-parses the viewed task
/// in full with [`parse_task_file`].
pub fn load_all_tasks_light(project: &ProjectContext) -> Result<Vec<Task>, TaskError> {
    let mut tasks = read_task_dir_inner(
        &project.tasks_dir(),
        TaskOrigin::Local,
        TaskLoadMode::ViewLight,
    )?;
    tasks.extend(read_task_dir_inner(
        &project.archived_tasks_dir(),
        TaskOrigin::Archive,
        TaskLoadMode::ViewLight,
    )?);
    let legacy = project.backlog_path.join("completed");
    tasks.extend(read_task_dir_inner(
        &legacy,
        TaskOrigin::Legacy,
        TaskLoadMode::ViewLight,
    )?);
    Ok(tasks)
}

/// Loads active tasks stripped to the fields a board card reads
/// (HDB-359; see `strip_to_card_light`), with the measured cost of
/// the load. Ordering and errors match [`load_tasks`].
pub fn load_tasks_card_light(
    project: &ProjectContext,
) -> Result<(Vec<Task>, TaskCardLoadStats), TaskError> {
    read_task_dir_counted(
        &project.tasks_dir(),
        TaskOrigin::Local,
        TaskLoadMode::CardLight,
    )
}

/// Loads archived tasks stripped to card fields (HDB-359), from
/// `archive/tasks` and the legacy completed directory exactly like
/// [`load_archived_tasks`], with the summed measured cost.
pub fn load_archived_tasks_card_light(
    project: &ProjectContext,
) -> Result<(Vec<Task>, TaskCardLoadStats), TaskError> {
    let (mut tasks, mut stats) = read_task_dir_counted(
        &project.archived_tasks_dir(),
        TaskOrigin::Archive,
        TaskLoadMode::CardLight,
    )?;
    let legacy = project.backlog_path.join("completed");
    let (legacy_tasks, legacy_stats) =
        read_task_dir_counted(&legacy, TaskOrigin::Legacy, TaskLoadMode::CardLight)?;
    tasks.extend(legacy_tasks);
    stats.absorb(legacy_stats);
    Ok((tasks, stats))
}

/// Parses one task file in full, mirroring the directory reader: `Ok(None)`
/// when the parser would silently skip the file, `Err` on IO failure.
pub fn parse_task_file(path: &Path) -> Result<Option<Task>, TaskError> {
    match read_one_task(path) {
        TaskReadOutcome::Loaded(task) => Ok(Some(task)),
        TaskReadOutcome::Skip => Ok(None),
        TaskReadOutcome::Io(error) => Err(error),
    }
}

/// Parses one task file stripped to the card-light fields of
/// [`load_tasks_card_light`], stamped with `origin` exactly like the
/// directory loaders stamp it (HDB-370): the incremental board index
/// reparses only the files whose stamp moved through this seam, so a
/// changed file can never enter the index with a different field set
/// than a cold directory load would have produced. `Ok(None)` when
/// the parser would silently skip the file, `Err` on IO failure.
pub fn parse_task_file_card_light(
    path: &Path,
    origin: TaskOrigin,
) -> Result<Option<Task>, TaskError> {
    match read_one_task(path) {
        TaskReadOutcome::Loaded(mut task) => {
            strip_to_card_light(&mut task);
            task.archived = origin.is_archived();
            task.origin = origin;
            Ok(Some(task))
        }
        TaskReadOutcome::Skip => Ok(None),
        TaskReadOutcome::Io(error) => Err(error),
    }
}

/// Reads a task directory through the rebuildable cache at `cache_path`.
///
/// Entries whose stamp still matches the manifest are served from the
/// decoded cache; changed, added or uncached entries are parsed with the
/// exact direct-read path (`read_one_task`, including skip and IO-error
/// semantics). When the manifest changed, the new cache is published
/// atomically; every cache failure is ignored and degrades to the same
/// tasks the direct read would return.
#[cfg(test)]
fn read_task_dir_cached(
    directory: &Path,
    origin: TaskOrigin,
    entries: &[PathBuf],
    cache_path: &Path,
    mode: TaskLoadMode,
) -> Result<Vec<Task>, TaskError> {
    // Stat validation and cache decode are independent: run them
    // concurrently (each keeps its own bounded workers) so syscall latency
    // overlaps decode CPU work instead of serializing behind it.
    let (stamps, cached_entries) = std::thread::scope(|scope| {
        let stat_handle = scope.spawn(|| stat_entries(entries));
        let cached_entries = load_task_cache(cache_path, directory, mode);
        let stamps = stat_handle.join().expect("task stat worker panicked");
        (stamps, cached_entries)
    });
    Ok(read_task_dir_resolved(
        directory,
        origin,
        entries,
        cache_path,
        mode,
        stamps,
        cached_entries,
    )?
    .0)
}

/// Resolves entries against already-statted stamps and already-decoded
/// cache entries. Split from `read_task_dir_cached` so the directory
/// reader can overlap listing and stat with the cache decode.
fn read_task_dir_resolved(
    directory: &Path,
    origin: TaskOrigin,
    entries: &[PathBuf],
    cache_path: &Path,
    mode: TaskLoadMode,
    stamps: Vec<Option<FileStamp>>,
    cached_entries: Option<(Vec<(String, CacheEntry)>, Vec<u32>)>,
) -> Result<(Vec<Task>, TaskCardLoadStats), TaskError> {
    let timing = perf_timing_enabled();
    let cache_start = timing.then(Instant::now);
    let cache_absent = cached_entries.is_none();
    let mut dirty = cache_absent;
    let (cached_list, perm) = cached_entries.unwrap_or_default();
    // Cached entries are in file-name order (as the encoder wrote them) and
    // `entries` is sorted by path, so hits resolve by a merge walk: cached
    // names sorting before the current file are deletions, a matching name
    // with a matching stamp is a hit, anything else is reparsed.
    let mut cached_iter = cached_list.into_iter().peekable();
    // Hits stream into `hit_outcomes` in entry order; misses are parsed in
    // batch below and merged back by index, so no large Option slot array
    // is materialized for the common all-hit path.
    let mut hit_outcomes: Vec<TaskReadOutcome> = Vec::with_capacity(entries.len());
    let mut miss_indexes: Vec<usize> = Vec::new();
    for (index, path) in entries.iter().enumerate() {
        let name = path.file_name().and_then(|name| name.to_str());
        if let Some(current) = name {
            while cached_iter
                .peek()
                .is_some_and(|(cached_name, _)| cached_name.as_str() < current)
            {
                cached_iter.next();
                dirty = true;
            }
        }
        let hit = match (name, stamps[index]) {
            (Some(current), Some(stamp)) => match cached_iter.peek() {
                Some((cached_name, entry)) if cached_name == current && entry.stamp == stamp => {
                    let (_, entry) = cached_iter.next().expect("peeked cache entry");
                    Some(entry.outcome)
                }
                _ => None,
            },
            _ => None,
        };
        match hit {
            Some(CacheOutcome::Loaded(mut task)) => {
                task.file_path = Some(path.clone());
                hit_outcomes.push(TaskReadOutcome::Loaded(task));
            }
            Some(CacheOutcome::Skip) => {
                hit_outcomes.push(TaskReadOutcome::Skip);
            }
            None => {
                dirty = true;
                miss_indexes.push(index);
            }
        }
    }
    if cached_iter.next().is_some() {
        // Cached names with no current file (deletions at the tail, or
        // renames whose new name was already a miss above) must drop out
        // of the manifest.
        dirty = true;
    }
    let miss_outcomes: Vec<TaskReadOutcome> = if miss_indexes.is_empty() {
        Vec::new()
    } else {
        let miss_paths: Vec<PathBuf> = miss_indexes
            .iter()
            .map(|&index| entries[index].clone())
            .collect();
        read_task_entries(&miss_paths)
    };
    let mut outcomes: Vec<TaskReadOutcome> = Vec::with_capacity(entries.len());
    let mut hit_iter = hit_outcomes.into_iter();
    let mut miss_iter = miss_outcomes.into_iter();
    let mut miss_pos = 0usize;
    for index in 0..entries.len() {
        if miss_pos < miss_indexes.len() && miss_indexes[miss_pos] == index {
            outcomes.push(miss_iter.next().expect("one outcome per miss"));
            miss_pos += 1;
        } else {
            outcomes.push(hit_iter.next().expect("one outcome per hit"));
        }
    }
    let has_io = outcomes
        .iter()
        .any(|outcome| matches!(outcome, TaskReadOutcome::Io(_)));
    // On a light path, hits are stripped, so only a from-scratch build
    // (every outcome freshly parsed in full) may be encoded back; a later
    // full load refreshes a manifest whose files changed meanwhile.
    if dirty && !has_io && (mode == TaskLoadMode::Full || cache_absent) {
        let names: Option<Vec<String>> = entries
            .iter()
            .map(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_owned)
            })
            .collect();
        let stamp_values: Option<Vec<FileStamp>> = stamps.iter().copied().collect();
        if let (Some(names), Some(stamp_values)) = (names, stamp_values) {
            if let Some(bytes) = encode_task_cache(directory, &names, &stamp_values, &outcomes) {
                let _ = write_task_cache_atomic(cache_path, &bytes);
            }
        }
    }
    apply_load_mode_strip(&mut outcomes, mode);
    if let Some(start) = cache_start {
        perf_add(&PERF_CACHE_NS, start);
    }
    let stats = TaskCardLoadStats {
        entries_scanned: entries.len(),
        // Only misses open their Markdown; hits decode from the cache.
        markdown_opens: miss_indexes.len(),
        cache_hits: entries.len() - miss_indexes.len(),
    };
    // Fully-hot loads reuse the stored ID permutation instead of sorting.
    if miss_indexes.is_empty() && perm_is_valid(&outcomes, &perm) {
        let mut slots: Vec<Option<Task>> = outcomes
            .into_iter()
            .map(|outcome| match outcome {
                TaskReadOutcome::Loaded(task) => Some(task),
                _ => None,
            })
            .collect();
        let mut tasks = Vec::with_capacity(perm.len());
        for &index in &perm {
            let mut task = slots[index as usize]
                .take()
                .expect("validated permutation index");
            task.archived = origin.is_archived();
            task.origin = origin;
            tasks.push(task);
        }
        return Ok((tasks, stats));
    }
    assemble_task_outcomes(outcomes, origin).map(|tasks| (tasks, stats))
}

/// Readiness verdict derived from dependencies and configured statuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskReadiness {
    /// Work can start now.
    pub is_ready: bool,
    /// At least one dependency is unfinished or unresolved.
    pub is_blocked: bool,
    /// Resolved dependencies not yet finished.
    pub blocking_dependencies: Vec<String>,
    /// Dependency IDs that did not resolve exactly once.
    pub missing_dependencies: Vec<String>,
}

/// Terminal status is the last configured status.
#[must_use]
pub fn terminal_status(config: &BacklogConfig) -> Option<&str> {
    config
        .statuses
        .last()
        .map(String::as_str)
        .filter(|status| !status.trim().is_empty())
}

/// Initial status is the first configured status.
#[must_use]
pub fn initial_status(config: &BacklogConfig) -> Option<&str> {
    config
        .statuses
        .first()
        .map(String::as_str)
        .filter(|status| !status.trim().is_empty())
}

fn status_equals(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

/// Whether a task status equals the configured terminal status.
#[must_use]
pub fn is_terminal_status(status: &str, config: &BacklogConfig) -> bool {
    terminal_status(config).is_some_and(|terminal| status_equals(status, terminal))
}

/// Whether a task status equals the configured initial status.
#[must_use]
pub fn is_initial_status(status: &str, config: &BacklogConfig) -> bool {
    initial_status(config).is_some_and(|initial| status_equals(status, initial))
}

/// Computes readiness for one task across the whole visible corpus.
#[must_use]
pub fn task_readiness(task: &Task, all_tasks: &[Task], config: &BacklogConfig) -> TaskReadiness {
    let empty = TaskReadiness {
        is_ready: false,
        is_blocked: false,
        blocking_dependencies: Vec::new(),
        missing_dependencies: Vec::new(),
    };
    if task.archived || is_terminal_status(&task.status, config) {
        return empty;
    }
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let mut blocking = Vec::new();
    let mut missing = Vec::new();
    for dependency in &task.dependencies {
        let matches: Vec<&Task> = all_tasks
            .iter()
            .filter(|candidate| task_ids_equal(dependency, &candidate.id, &prefix))
            .collect();
        if matches.len() != 1 {
            missing.push(dependency.clone());
        } else if !is_terminal_status(&matches[0].status, config) {
            blocking.push(matches[0].id.clone());
        }
    }
    let is_blocked = !blocking.is_empty() || !missing.is_empty();
    TaskReadiness {
        is_ready: !is_blocked && is_initial_status(&task.status, config),
        is_blocked,
        blocking_dependencies: blocking,
        missing_dependencies: missing,
    }
}

/// Hash index over a corpus that answers dependency lookups for readiness
/// without scanning every task per dependency.
///
/// Equivalence with [`task_readiness`] is exact by construction: every task
/// is filed under both keys a truly equal identifier can share (its bare
/// numeric body and its fallback normalized form), candidate buckets are
/// merged, and every candidate is still confirmed with [`task_ids_equal`].
/// The index is derived in memory per snapshot and rebuildable at will; it
/// changes no ranking, order or error behaviour.
pub struct ReadinessIndex<'a> {
    tasks: &'a [Task],
    prefix: String,
    by_key: HashMap<String, Vec<usize>>,
}

impl<'a> ReadinessIndex<'a> {
    /// Builds the index over `tasks` (the same corpus `task_readiness`
    /// would scan linearly).
    #[must_use]
    pub fn new(tasks: &'a [Task], config: &BacklogConfig) -> Self {
        let prefix = config
            .task_prefix
            .clone()
            .unwrap_or_else(|| "task".to_string());
        let mut by_key: HashMap<String, Vec<usize>> = HashMap::new();
        for (position, task) in tasks.iter().enumerate() {
            if let Some(body) = numeric_body_key(&task.id) {
                by_key.entry(format!("#{body}")).or_default().push(position);
            }
            by_key
                .entry(format!("${}", fallback_id_norm(&task.id, &prefix)))
                .or_default()
                .push(position);
        }
        Self {
            tasks,
            prefix,
            by_key,
        }
    }

    /// Computes readiness with exactly the semantics of [`task_readiness`].
    #[must_use]
    pub fn readiness(&self, task: &Task, config: &BacklogConfig) -> TaskReadiness {
        let empty = TaskReadiness {
            is_ready: false,
            is_blocked: false,
            blocking_dependencies: Vec::new(),
            missing_dependencies: Vec::new(),
        };
        if task.archived || is_terminal_status(&task.status, config) {
            return empty;
        }
        let mut blocking = Vec::new();
        let mut missing = Vec::new();
        for dependency in &task.dependencies {
            let mut candidates: Vec<usize> = Vec::new();
            if let Some(body) = numeric_body_key(dependency) {
                if let Some(bucket) = self.by_key.get(&format!("#{body}")) {
                    candidates.extend(bucket.iter().copied());
                }
            }
            if let Some(bucket) = self
                .by_key
                .get(&format!("${}", fallback_id_norm(dependency, &self.prefix)))
            {
                for &position in bucket {
                    if !candidates.contains(&position) {
                        candidates.push(position);
                    }
                }
            }
            let matches: Vec<&Task> = candidates
                .iter()
                .map(|&position| &self.tasks[position])
                .filter(|candidate| task_ids_equal(dependency, &candidate.id, &self.prefix))
                .collect();
            if matches.len() != 1 {
                missing.push(dependency.clone());
            } else if !is_terminal_status(&matches[0].status, config) {
                blocking.push(matches[0].id.clone());
            }
        }
        let is_blocked = !blocking.is_empty() || !missing.is_empty();
        TaskReadiness {
            is_ready: !is_blocked && is_initial_status(&task.status, config),
            is_blocked,
            blocking_dependencies: blocking,
            missing_dependencies: missing,
        }
    }
}

fn priority_rank(priority: Option<&str>, config: &BacklogConfig) -> usize {
    let Some(priority) = priority else {
        return 0;
    };
    let normalized = priority.trim().to_lowercase();
    let options = crate::config::priority_options(config);
    match options.iter().position(|(_, value)| *value == normalized) {
        Some(index) => options.len() - index,
        None => 0,
    }
}

/// Sorts tasks according to the oracle's named orders.
#[must_use]
pub fn sort_tasks(tasks: &[Task], sort_field: Option<&str>, config: &BacklogConfig) -> Vec<Task> {
    let sorted = tasks.to_vec();
    let field = sort_field.map(|value| value.to_lowercase());
    // Priority rank depends only on (priority, config): precompute it once
    // per task instead of rebuilding the configured options on every
    // comparison. Rank values are identical, so ordering is unchanged.
    let mut rank_cache: HashMap<Option<String>, usize> = HashMap::new();
    let mut decorated: Vec<(usize, Task)> = Vec::with_capacity(sorted.len());
    for task in sorted {
        let key = task.priority.clone();
        let rank = match rank_cache.get(&key) {
            Some(rank) => *rank,
            None => {
                let rank = priority_rank(task.priority.as_deref(), config);
                rank_cache.insert(key, rank);
                rank
            }
        };
        decorated.push((rank, task));
    }
    decorated.sort_by(
        |(left_weight, left), (right_weight, right)| match field.as_deref() {
            Some("id") => compare_task_ids(&left.id, &right.id),
            Some("priority") => right_weight
                .cmp(left_weight)
                .then_with(|| compare_task_ids(&left.id, &right.id)),
            Some("ordinal") => match (left.ordinal, right.ordinal) {
                (Some(left_ordinal), Some(right_ordinal)) => left_ordinal
                    .cmp(&right_ordinal)
                    .then_with(|| compare_task_ids(&left.id, &right.id)),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => compare_task_ids(&left.id, &right.id),
            },
            _ => match (left.ordinal, right.ordinal) {
                (Some(left_ordinal), Some(right_ordinal)) => {
                    if left_ordinal != right_ordinal {
                        return left_ordinal.cmp(&right_ordinal);
                    }
                    right_weight
                        .cmp(left_weight)
                        .then_with(|| compare_task_ids(&left.id, &right.id))
                }
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => right_weight
                    .cmp(left_weight)
                    .then_with(|| compare_task_ids(&left.id, &right.id)),
            },
        },
    );
    decorated.into_iter().map(|(_, task)| task).collect()
}

/// Groups ordered tasks into the sections the plain list prints.
#[must_use]
pub fn section_tasks(
    tasks: &[Task],
    sort_field: Option<&str>,
    statuses: &[String],
) -> Vec<(Option<String>, Vec<Task>)> {
    if sort_field.is_some_and(|field| field.eq_ignore_ascii_case("priority")) {
        return vec![(None, tasks.to_vec())];
    }
    let mut groups: Vec<(String, Vec<Task>)> = Vec::new();
    let canonical_for = |status: &str| -> String {
        statuses
            .iter()
            .find(|configured| status_equals(configured, status))
            .cloned()
            .unwrap_or_else(|| status.trim().to_string())
    };
    for task in tasks {
        let canonical = canonical_for(&task.status);
        if let Some((_, bucket)) = groups.iter_mut().find(|(name, _)| *name == canonical) {
            bucket.push(task.clone());
        } else {
            groups.push((canonical, vec![task.clone()]));
        }
    }
    let mut ordered: Vec<(Option<String>, Vec<Task>)> = Vec::new();
    for status in statuses {
        if let Some(position) = groups.iter().position(|(name, _)| name == status) {
            let (_, bucket) = groups.remove(position);
            ordered.push((Some(status.clone()), bucket));
        }
    }
    for (name, bucket) in groups {
        ordered.push((Some(name), bucket));
    }
    ordered
}
