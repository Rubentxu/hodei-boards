//! Incremental derived board index (HDB-370, R12-PERF).
//!
//! One shared, derived projection of the task corpus serves every
//! board read of the local server (`/api/board/summary`,
//! `/api/board/cards`, `/api/history/tasks`) instead of rescanning
//! and materializing the whole universe per request (the O(N)
//! decode + stat + sort HDB-363 measured at 100.000 tasks). Markdown
//! stays the authority: the index is rebuildable from the corpus at
//! any time, holds only card-light rows, and is a cache, never a
//! second source of records.
//!
//! What the index holds, per snapshot generation:
//!
//! - one card-light [`Task`] per Markdown file in `tasks/`,
//!   `archive/tasks/` and the legacy `completed/` directory — the
//!   exact field set the directory loaders produce in CardLight
//!   mode, bodies never retained;
//! - the file stamp of each row (`size`, `mtime` secs/nanos,
//!   `inode`, `mode` — the same stamp the on-disk task cache and
//!   the cursor `snapshotRevision` already use), formatted for the
//!   revision exactly as fresh metadata would be;
//! - materialized orders (entry indices, never duplicated rows):
//!   manual board order, terminal-column recency, and history
//!   order over actives and over archived rows — all sorted with
//!   the shared `crate::query_core` comparators, so the index
//!   feeds the query core and never re-implements its semantics;
//! - incremental summary counters over the active rows (status
//!   buckets, assignee/label/priority facets, terminal and
//!   duplicate-id counts) computed by the same counting rules the
//!   summary read applied inline.
//!
//! Freshness: every board read first validates the corpus stamps
//! by listing the three directories and statting each Markdown
//! file (no opens). Unchanged stamps serve the snapshot as-is;
//! added, removed or stamp-moved files are diffed and only those
//! files are reparsed (through
//! `task::parse_task_file_card_light`, the cold-load field set) —
//! orders and counters rebuild once per changed generation, never
//! per request. A human edit therefore shows in the next read,
//! and no response serves a snapshot a newer validation already
//! superseded. The declared detection limit is the stamp's own:
//! a content change preserving size, mtime, inode and mode at
//! once is invisible until the stamps move (the same limit the
//! pre-existing on-disk cache declares).
//!
//! Hosted profile: the on-disk task cache stays disabled under
//! `HODEI_BOARDS_HOSTED_MODE` by design (it is keyed only by
//! directory path and must never cross principals). The index
//! instead lives in memory per process, shared by the gated
//! state's reads but never across principals: every gated read
//! still applies the `hosted_visible_tasks` cut per request over
//! indexed rows before counting or paging, so a withheld row
//! moves no count and appears in no page. The index removes the
//! per-request Markdown opens HDB-363 quantified in hosted mode
//! (one cold open per file per process, then stamp validation),
//! and it is bounded by the same corpus budget below; deleting
//! the process (or the on-disk cache, which the index does not
//! need) regenerates it from Markdown with no loss.
//!
//! Budgets (declared before measurement, see
//! `compat/evidence/hdb-370/README.md`): a corpus larger than
//! `max_entries`, or a warm validation slower than the warm
//! latency budget, fails the read with a typed budget error
//! (HTTP 503 + `Retry-After` at the HTTP surface) instead of an
//! unbounded scan — the client shows the error and never a fake
//! success. The warm latency budget is `warm_validation_ms` per
//! started 100.000-file block of the corpus (250 ms at the AC1
//! scale of 100.000, 750 ms at 300.000): validation is linear in
//! the corpus, so the declared degradation envelope stays
//! servable instead of refusing everything past 100.000. All
//! knobs are env-tunable for tests and operations
//! (`HODEI_BOARDS_BUDGET_MAX_ENTRIES`,
//! `HODEI_BOARDS_BUDGET_WARM_VALIDATION_MS`,
//! `HODEI_BOARDS_BUDGET_RETRY_AFTER_SECS`); the cold build is
//! exempt from the latency budget because the first read pays it
//! by definition.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard};
use std::time::Instant;

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{
    self, Task, TaskCardLoadStats, TaskOrigin,
};
use serde_json::{json, Value};

/// Default corpus cap of the board budgets: above this many task
/// files a board read answers the typed budget error. 300.000
/// serves (with the declared degraded bounds); the cap only cuts
/// corpora beyond the declared envelope.
pub(crate) const DEFAULT_MAX_CORPUS_ENTRIES: usize = 300_000;
/// Default warm-validation latency budget in milliseconds: a
/// steady-state validation (directory listing + parallel stat +
/// stamp diff) slower than this answers the typed budget error.
pub(crate) const DEFAULT_WARM_VALIDATION_MS: u64 = 250;
/// Default `Retry-After` (seconds) of a budget-exceeded answer.
pub(crate) const DEFAULT_RETRY_AFTER_SECS: u64 = 5;

/// Declared, env-tunable budgets of the board index (see the
/// module contract). Read once at index construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BoardBudgets {
    /// Maximum task files the index will serve.
    pub max_entries: usize,
    /// Warm validation latency budget, milliseconds.
    pub warm_validation_ms: u64,
    /// `Retry-After` seconds of a budget-exceeded answer.
    pub retry_after_secs: u64,
}

impl Default for BoardBudgets {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_CORPUS_ENTRIES,
            warm_validation_ms: DEFAULT_WARM_VALIDATION_MS,
            retry_after_secs: DEFAULT_RETRY_AFTER_SECS,
        }
    }
}

impl BoardBudgets {
    /// Budgets from the environment over the declared defaults;
    /// unparsable values keep the default (operations override,
    /// never silently shrink to zero).
    #[must_use]
    pub(crate) fn from_env() -> Self {
        let parse_usize = |name: &str, fallback: usize| -> usize {
            std::env::var(name)
                .ok()
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(fallback)
        };
        let parse_u64 = |name: &str, fallback: u64| -> u64 {
            std::env::var(name)
                .ok()
                .and_then(|value| value.trim().parse::<u64>().ok())
                .unwrap_or(fallback)
        };
        Self {
            max_entries: parse_usize(
                "HODEI_BOARDS_BUDGET_MAX_ENTRIES",
                DEFAULT_MAX_CORPUS_ENTRIES,
            ),
            warm_validation_ms: parse_u64(
                "HODEI_BOARDS_BUDGET_WARM_VALIDATION_MS",
                DEFAULT_WARM_VALIDATION_MS,
            ),
            retry_after_secs: parse_u64(
                "HODEI_BOARDS_BUDGET_RETRY_AFTER_SECS",
                DEFAULT_RETRY_AFTER_SECS,
            ),
        }
    }
}

/// One budget breach, classified for HTTP rendering. Carries only
/// numbers — never task content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct BoardBudgetExceeded {
    /// Stable machine kind: `corpus_entries` or
    /// `warm_validation_latency`.
    pub kind: &'static str,
    /// Task files found in the corpus directories.
    pub corpus_entries: usize,
    /// Corpus cap that was exceeded (corpus kind) or the served
    /// corpus size at the time (latency kind).
    pub max_entries: usize,
    /// Warm validation budget in milliseconds.
    pub warm_validation_ms: u64,
    /// Elapsed warm validation milliseconds (latency kind; 0 for
    /// the corpus kind).
    pub elapsed_ms: u64,
    /// `Retry-After` seconds the answer carries.
    pub retry_after_secs: u64,
}

impl BoardBudgetExceeded {
    /// Human-readable message (no record content).
    #[must_use]
    pub(crate) fn message(&self) -> String {
        if self.kind == "corpus_entries" {
            format!(
                "board budget exceeded: corpus_entries {} exceeds maximum {}",
                self.corpus_entries, self.max_entries
            )
        } else {
            format!(
                "board budget exceeded: warm validation took {} ms (budget {} ms)",
                self.elapsed_ms, self.warm_validation_ms
            )
        }
    }

    /// JSON `budget` object of the typed HTTP answer.
    #[must_use]
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "kind": self.kind,
            "corpusEntries": self.corpus_entries,
            "maxEntries": self.max_entries,
            "warmValidationBudgetMs": self.warm_validation_ms,
            "elapsedMs": self.elapsed_ms,
            "retryAfterSeconds": self.retry_after_secs,
        })
    }
}

/// Failure of one index freshness pass. Load failures of a whole
/// directory group are not errors here: they are stored on the
/// snapshot (the summary's partial-failure surface names them,
/// exactly like the per-request loaders did). Only a budget
/// breach aborts the read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BoardIndexError {
    /// The declared budget was exceeded; the read must answer the
    /// typed budget error, never serve the snapshot.
    Budget(BoardBudgetExceeded),
}

/// Renders a budget breach as the typed HTTP answer shared by the
/// board endpoints: 503, `{error, code, budget}` JSON and a
/// `Retry-After` header. No page, count or partial success is
/// claimed beside it.
pub(crate) fn budget_exceeded_response(exceeded: &BoardBudgetExceeded) -> Response {
    let retry_after = exceeded.retry_after_secs.to_string();
    let body = json!({
        "error": exceeded.message(),
        "code": "HDB370_BUDGET_EXCEEDED",
        "budget": exceeded.to_json(),
    });
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [
            (header::CONTENT_TYPE, "application/json;charset=utf-8"),
            (header::RETRY_AFTER, retry_after.as_str()),
        ],
        body.to_string(),
    )
        .into_response()
}

/// Freshness stamp of one task file — the same fields the task
/// cache manifest and the cursor snapshot revision capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct FileStamp370 {
    size: u64,
    secs: i64,
    nanos: u32,
    inode: u64,
    mode: u32,
}

impl FileStamp370 {
    /// Formats the stamp exactly as `query_core`'s fresh-metadata
    /// stamp does (`len:secs:nanos:inode:mode:`), so revisions
    /// over indexed rows are byte-identical.
    fn format(self) -> String {
        format!(
            "{}:{}:{}:{}:{}:",
            self.size, self.secs, self.nanos, self.inode, self.mode
        )
    }
}

/// Captures the stamp of one file with the same conversion the
/// snapshot revision applies to fresh metadata.
fn stamp_of(path: &Path) -> Option<FileStamp370> {
    let metadata = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let (inode, mode) = {
        use std::os::unix::fs::MetadataExt;
        (metadata.ino(), metadata.mode())
    };
    #[cfg(not(unix))]
    let (inode, mode) = (0u64, 0u32);
    let (secs, nanos) = match metadata.modified() {
        Ok(time) => match time.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => (d.as_secs() as i64, d.subsec_nanos()),
            Err(e) => (-(e.duration().as_secs() as i64), 0),
        },
        Err(_) => (0, 0),
    };
    Some(FileStamp370 {
        size: metadata.len(),
        secs,
        nanos,
        inode,
        mode,
    })
}

/// Applies `measure` to every item, fanning large inputs out to
/// scoped workers capped at 8 (the directory readers' pattern):
/// result order always matches input order.
fn parallel_map<T, R>(items: &[T], measure: fn(&T) -> R) -> Vec<R>
where
    T: Sync,
    R: Send,
{
    parallel_map_with(items, measure, 8)
}

/// `parallel_map` with an explicit worker cap. The validation
/// scan stats syscall-bound files (latency, not CPU), so it runs
/// with a wider fan-out than the parse path.
fn parallel_map_with<T, R>(items: &[T], measure: fn(&T) -> R, max_workers: usize) -> Vec<R>
where
    T: Sync,
    R: Send,
{
    const PARALLEL_MIN: usize = 64;
    let workers = std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1)
        .min(max_workers.max(1));
    if workers <= 1 || items.len() < PARALLEL_MIN {
        return items.iter().map(&measure).collect();
    }
    let chunk_size = items.len().div_ceil(workers);
    std::thread::scope(|scope| {
        let handles: Vec<_> = items
            .chunks(chunk_size)
            .map(|chunk| scope.spawn(move || chunk.iter().map(&measure).collect::<Vec<_>>()))
            .collect();
        let mut out = Vec::with_capacity(items.len());
        for handle in handles {
            out.extend(handle.join().expect("board index worker panicked"));
        }
        out
    })
}

/// Observable board-read metrics (AC4): per-endpoint latency
/// samples, index hit/rebuild counters and cumulative load costs.
/// Numbers only — no task content ever enters this state.
pub(crate) struct BoardMetrics {
    /// Recent latency samples (ms) per endpoint, capped.
    samples: Mutex<HashMap<&'static str, VecDeque<f64>>>,
    /// Requests answered by an unchanged snapshot.
    index_hits: AtomicU64,
    /// Freshness passes that applied a diff or rebuilt cold.
    index_rebuilds: AtomicU64,
    /// Reads refused with the typed budget error.
    budget_exceeded: AtomicU64,
    /// Cumulative directory-load cost (entries scanned, Markdown
    /// opens = misses, cache/index hits) across cold builds and
    /// incremental reparses.
    load_totals: Mutex<TaskCardLoadStats>,
}

impl Default for BoardMetrics {
    fn default() -> Self {
        Self {
            samples: Mutex::new(HashMap::new()),
            index_hits: AtomicU64::new(0),
            index_rebuilds: AtomicU64::new(0),
            budget_exceeded: AtomicU64::new(0),
            load_totals: Mutex::new(TaskCardLoadStats::default()),
        }
    }
}

impl BoardMetrics {
    const MAX_SAMPLES_PER_ENDPOINT: usize = 512;

    fn record_latency(&self, endpoint: &'static str, ms: f64) {
        let mut samples = self.samples.lock().expect("board metrics lock");
        let ring = samples.entry(endpoint).or_default();
        ring.push_back(ms);
        while ring.len() > Self::MAX_SAMPLES_PER_ENDPOINT {
            ring.pop_front();
        }
    }

    /// Nearest-rank percentile of one endpoint's recent samples,
    /// `None` until the first sample exists (never a fake zero).
    #[must_use]
    pub(crate) fn percentile(&self, endpoint: &str, fraction: f64) -> Option<f64> {
        let samples = self.samples.lock().expect("board metrics lock");
        let ring = samples.get(endpoint)?;
        if ring.is_empty() {
            return None;
        }
        let mut ordered: Vec<f64> = ring.iter().copied().collect();
        ordered.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
        let index = (fraction * ordered.len() as f64).ceil() as usize;
        let index = index.saturating_sub(1).min(ordered.len() - 1);
        Some(ordered[index])
    }

    fn record_index_hit(&self) {
        self.index_hits.fetch_add(1, Ordering::Relaxed);
    }

    fn record_rebuild(&self) {
        self.index_rebuilds.fetch_add(1, Ordering::Relaxed);
    }

    fn record_budget_exceeded(&self) {
        self.budget_exceeded.fetch_add(1, Ordering::Relaxed);
    }

    fn add_load_stats(&self, stats: TaskCardLoadStats) {
        self.load_totals
            .lock()
            .expect("board metrics lock")
            .absorb(stats);
    }

    /// Cumulative load totals: entries scanned, Markdown opens
    /// (cache misses) and hits without an open.
    #[must_use]
    pub(crate) fn load_totals(&self) -> TaskCardLoadStats {
        *self.load_totals.lock().expect("board metrics lock")
    }

    /// Starts a latency sample for one endpoint; the sample is
    /// recorded when the guard drops (every exit path of the read
    /// counts, errors included).
    #[must_use]
    pub(crate) fn guard(&self, endpoint: &'static str) -> LatencyGuard<'_> {
        LatencyGuard {
            metrics: self,
            endpoint,
            started: Instant::now(),
        }
    }

    /// Prometheus exposition of the board series. Endpoints
    /// without samples omit their latency series rather than
    /// reporting a misleading zero.
    pub(crate) fn render_board_metrics(
        &self,
        corpus_entries: usize,
        generation: u64,
        budgets: &BoardBudgets,
    ) -> String {
        let mut out = String::new();
        let mut series = |name: &str, help: &str, ty: &str, lines: Vec<String>| {
            if !lines.is_empty() {
                out.push_str(&format!("# HELP {name} {help}\n# TYPE {name} {ty}\n"));
                for line in lines {
                    out.push_str(&line);
                    out.push('\n');
                }
            }
        };
        let mut p50 = Vec::new();
        let mut p95 = Vec::new();
        for endpoint in ["board_summary", "board_cards", "history_tasks"] {
            if let Some(value) = self.percentile(endpoint, 0.50) {
                p50.push(format!(
                    "hodei_boards_board_latency_ms_p50{{endpoint=\"{endpoint}\"}} {value}"
                ));
            }
            if let Some(value) = self.percentile(endpoint, 0.95) {
                p95.push(format!(
                    "hodei_boards_board_latency_ms_p95{{endpoint=\"{endpoint}\"}} {value}"
                ));
            }
        }
        series(
            "hodei_boards_board_latency_ms_p50",
            "Median board read latency in milliseconds (recent samples).",
            "gauge",
            p50,
        );
        series(
            "hodei_boards_board_latency_ms_p95",
            "95th-percentile board read latency in milliseconds (recent samples).",
            "gauge",
            p95,
        );
        series(
            "hodei_boards_corpus_entries",
            "Task Markdown files in the indexed corpus directories.",
            "gauge",
            vec![format!("hodei_boards_corpus_entries {corpus_entries}")],
        );
        series(
            "hodei_boards_index_generation",
            "Board index snapshot generation (bumps per applied change).",
            "gauge",
            vec![format!("hodei_boards_index_generation {generation}")],
        );
        series(
            "hodei_boards_index_hits_total",
            "Board reads answered by an unchanged index snapshot.",
            "counter",
            vec![format!(
                "hodei_boards_index_hits_total {}",
                self.index_hits.load(Ordering::Relaxed)
            )],
        );
        series(
            "hodei_boards_index_rebuilds_total",
            "Index freshness passes that changed the snapshot.",
            "counter",
            vec![format!(
                "hodei_boards_index_rebuilds_total {}",
                self.index_rebuilds.load(Ordering::Relaxed)
            )],
        );
        series(
            "hodei_boards_budget_exceeded_total",
            "Board reads refused with the typed budget error.",
            "counter",
            vec![format!(
                "hodei_boards_budget_exceeded_total {}",
                self.budget_exceeded.load(Ordering::Relaxed)
            )],
        );
        series(
            "hodei_boards_budget_max_corpus_entries",
            "Declared corpus cap of the board budgets.",
            "gauge",
            vec![format!(
                "hodei_boards_budget_max_corpus_entries {}",
                budgets.max_entries
            )],
        );
        let totals = self.load_totals();
        series(
            "hodei_boards_cache_entries_scanned_total",
            "Directory entries examined by index (re)builds and validations.",
            "counter",
            vec![format!(
                "hodei_boards_cache_entries_scanned_total {}",
                totals.entries_scanned
            )],
        );
        series(
            "hodei_boards_cache_misses_total",
            "Markdown files opened (cache misses) by index builds and reparses.",
            "counter",
            vec![format!(
                "hodei_boards_cache_misses_total {}",
                totals.markdown_opens
            )],
        );
        series(
            "hodei_boards_cache_hits_total",
            "Entries served without opening their Markdown.",
            "counter",
            vec![format!(
                "hodei_boards_cache_hits_total {}",
                totals.cache_hits
            )],
        );
        if let Some(rss) = process_rss_bytes() {
            series(
                "hodei_boards_rss_bytes",
                "Resident set size of the serving process in bytes.",
                "gauge",
                vec![format!("hodei_boards_rss_bytes {rss}")],
            );
        }
        out
    }
}

/// RAII latency sample for one board read (see
/// [`BoardMetrics::guard`]).
pub(crate) struct LatencyGuard<'a> {
    metrics: &'a BoardMetrics,
    endpoint: &'static str,
    started: Instant,
}

impl Drop for LatencyGuard<'_> {
    fn drop(&mut self) {
        let ms = self.started.elapsed().as_secs_f64() * 1000.0;
        self.metrics.record_latency(self.endpoint, ms);
    }
}

/// Resident set size of this process in bytes (Linux `/proc`
/// self status; `None` where unavailable).
#[must_use]
pub(crate) fn process_rss_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            let kb: u64 = rest.trim().split_whitespace().next()?.parse().ok()?;
            return Some(kb * 1024);
        }
    }
    None
}

/// Summary counters over the active indexed rows — the exact
/// numbers `count_active_tasks` produced inline in the summary
/// read, materialized once per snapshot generation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ActiveTaskCounters {
    /// Active rows counted.
    pub active_count: usize,
    /// Counts by configured status (board order) then unknown
    /// statuses alphabetically.
    pub status_counts: Vec<(String, usize)>,
    /// Assignee facets, first-seen order over id-sorted rows.
    pub assignee_facets: Vec<(String, usize)>,
    /// Label facets, name order.
    pub label_facets: Vec<(String, usize)>,
    /// Normalized priority facets, name order.
    pub priority_facets: Vec<(String, usize)>,
    /// Active rows in the project's terminal status.
    pub terminal: usize,
    /// Distinct active ids occurring more than once.
    pub duplicate_ids: usize,
}

/// Immutable-by-convention snapshot content behind the index read
/// lock: readers borrow rows while holding the guard; writers
/// replace the whole derived state under the write lock. Rows are
/// stored as parallel vectors — the loaders' own `Vec<Task>`
/// buffer adopted whole at cold build (no second copy of the
/// corpus, whose transient twin would inflate peak RSS past the
/// declared budget), plus one stamp and one event key per row.
/// A row's path is its task's `file_path` (loaders always set
/// it); no path is ever cloned into a side map.
pub(crate) struct IndexData {
    /// Whether a cold build has published (errors included).
    built: bool,
    /// Monotonic snapshot counter, bumped per applied change.
    generation: u64,
    /// Config fingerprint the orders/counters were derived with.
    config_fingerprint: String,
    /// Every indexed card-light row, in cold-load order plus
    /// appends. `stamps[i]`/`events[i]` belong to `tasks[i]`.
    tasks: Vec<Task>,
    /// Validation stamp per row.
    stamps: Vec<FileStamp370>,
    /// `history_event` micros per row (`None` = Unknown),
    /// computed once per snapshot instead of per request.
    events: Vec<Option<i128>>,
    /// Row indices sorted by path: the hot validation zips the
    /// sorted scan against rows through this vector (no
    /// per-request hashing of 100k paths, and no second copy of
    /// every path in retained maps — RSS is a declared budget).
    /// Cold paths (diff detection, stamp formatting) binary
    /// search it.
    sorted_paths: Vec<u32>,
    /// Order-independent fingerprint of the (path, stamp) set:
    /// the hot validation recomputes it over the sorted-free
    /// scan and compares, instead of sorting 100k paths and
    /// zip-comparing through random row accesses per request.
    corpus_fingerprint: u128,
    /// Active entry indices in manual board order.
    board_order: Vec<usize>,
    /// Terminal-active entry indices in completion recency.
    terminal_order: Vec<usize>,
    /// Active entry indices in history order.
    active_history_order: Vec<usize>,
    /// Archived entry indices in history order.
    archived_history_order: Vec<usize>,
    /// Summary counters over the active entries.
    counters: ActiveTaskCounters,
    /// Active-directory load failure (summary `tasks` source).
    active_error: Option<String>,
    /// Archived-directory load failure (`archivedTasks` source).
    archived_error: Option<String>,
}

impl Default for IndexData {
    fn default() -> Self {
        Self {
            built: false,
            generation: 0,
            config_fingerprint: String::new(),
            tasks: Vec::new(),
            stamps: Vec::new(),
            events: Vec::new(),
            sorted_paths: Vec::new(),
            corpus_fingerprint: 0,
            board_order: Vec::new(),
            terminal_order: Vec::new(),
            active_history_order: Vec::new(),
            archived_history_order: Vec::new(),
            counters: ActiveTaskCounters::default(),
            active_error: None,
            archived_error: None,
        }
    }
}

impl IndexData {
    /// Corpus size of this snapshot (indexed files).
    #[must_use]
    pub(crate) fn corpus_entries(&self) -> usize {
        self.tasks.len()
    }

    /// Snapshot generation.
    #[must_use]
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Entry index of one corpus path by binary search over the
    /// sorted-path vector (`None` when the file is not indexed).
    fn position_of(&self, path: &Path) -> Option<usize> {
        self.sorted_paths
            .binary_search_by(|&index| {
                self.tasks[index as usize]
                    .file_path
                    .as_deref()
                    .unwrap_or_else(|| Path::new(""))
                    .cmp(path)
            })
            .ok()
            .map(|slot| self.sorted_paths[slot] as usize)
    }

    /// Formatted stamp of one row for snapshot revisions: the
    /// captured stamp formatted on demand (cold path — warm
    /// pages reuse the revision cache), or empty when the row's
    /// file is not indexed (the fresh-metadata path's
    /// missing-metadata case).
    #[must_use]
    pub(crate) fn stamp_of(&self, task: &Task) -> String {
        task.file_path
            .as_ref()
            .and_then(|path| self.position_of(path))
            .map(|index| self.stamps[index].format())
            .unwrap_or_default()
    }

    /// Active-directory load failure, when the last build failed.
    #[must_use]
    pub(crate) fn active_error(&self) -> Option<&str> {
        self.active_error.as_deref()
    }

    /// Archived-directory load failure, when the last build failed.
    #[must_use]
    pub(crate) fn archived_error(&self) -> Option<&str> {
        self.archived_error.as_deref()
    }

    /// Summary counters of this snapshot.
    #[must_use]
    pub(crate) fn counters(&self) -> &ActiveTaskCounters {
        &self.counters
    }

    /// Number of indexed archived rows.
    #[must_use]
    pub(crate) fn archived_count(&self) -> usize {
        self.tasks
            .iter()
            .filter(|task| task.origin != TaskOrigin::Local)
            .count()
    }

    /// Active rows cloned for the gated (hosted) cut, which
    /// consumes owned tasks like the loaders did.
    #[must_use]
    pub(crate) fn active_tasks_cloned(&self) -> Vec<Task> {
        self.tasks
            .iter()
            .filter(|task| task.origin == TaskOrigin::Local)
            .cloned()
            .collect()
    }

    /// Archived rows cloned for the gated cut.
    #[must_use]
    pub(crate) fn archived_tasks_cloned(&self) -> Vec<Task> {
        self.tasks
            .iter()
            .filter(|task| task.origin != TaskOrigin::Local)
            .cloned()
            .collect()
    }

    /// The board universe of one request as borrowed rows: the
    /// materialized manual order, or the terminal recency order
    /// when the request names the terminal status, filtered by
    /// the request's status spelling — the same rows and order
    /// `board_cards_page` derives from a loaded universe.
    #[must_use]
    pub(crate) fn board_universe<'a>(
        &'a self,
        status_id: Option<&str>,
        terminal: bool,
    ) -> Vec<&'a Task> {
        let order = if terminal {
            &self.terminal_order
        } else {
            &self.board_order
        };
        order
            .iter()
            .filter_map(|&index| self.tasks.get(index))
            .filter(|task| {
                status_id
                    .is_none_or(|want| task.status.trim().eq_ignore_ascii_case(want.trim()))
            })
            .collect()
    }

    /// History inputs: every active row in history order with its
    /// parallel event keys, and every archived row likewise.
    #[must_use]
    pub(crate) fn history_slices<'a>(&'a self) -> (Vec<&'a Task>, Vec<Option<i128>>, Vec<&'a Task>, Vec<Option<i128>>) {
        let gather = |order: &[usize]| -> (Vec<&'a Task>, Vec<Option<i128>>) {
            let mut tasks = Vec::with_capacity(order.len());
            let mut events = Vec::with_capacity(order.len());
            for &index in order {
                if let Some(task) = self.tasks.get(index) {
                    tasks.push(task);
                    events.push(self.events[index]);
                }
            }
            (tasks, events)
        };
        let (active, active_events) = gather(&self.active_history_order);
        let (archived, archived_events) = gather(&self.archived_history_order);
        (active, active_events, archived, archived_events)
    }
}

/// Config fingerprint of the derived state: the configured
/// statuses plus the terminal status they resolve to (the only
/// config inputs the orders and counters read). A change forces a
/// derived rebuild without any file IO.
fn config_fingerprint(configured: &[String], config: &BacklogConfig) -> String {
    let terminal = task::terminal_status(config).unwrap_or("");
    sha256_hex(
        format!(
            "{}\u{0}terminal={terminal}",
            configured.join("\u{0}")
        )
        .as_bytes(),
    )
}

/// Rebuilds every derived structure of the snapshot from its
/// rows: the sorted-path vector, the four materialized orders
/// (with the shared query-core comparators) and the active
/// counters. Runs once per changed generation, under the write
/// lock; hot reads never pay it.
fn rebuild_derived(
    data: &mut IndexData,
    configured: &[String],
    config: &BacklogConfig,
) {
    use crate::query_core::{board_order_cmp, history_order_cmp, terminal_order_cmp};

    data.sorted_paths = data
        .tasks
        .iter()
        .enumerate()
        .map(|(index, _)| index as u32)
        .collect();
    data.sorted_paths.sort_by(|left, right| {
        data.tasks[*left as usize]
            .file_path
            .as_deref()
            .unwrap_or_else(|| Path::new(""))
            .cmp(
                data.tasks[*right as usize]
                    .file_path
                    .as_deref()
                    .unwrap_or_else(|| Path::new("")),
            )
    });

    let task_of = |index: &usize| &data.tasks[*index];
    let mut board_order: Vec<usize> = data
        .tasks
        .iter()
        .enumerate()
        .filter(|(_, task)| task.origin == TaskOrigin::Local)
        .map(|(index, _)| index)
        .collect();
    board_order.sort_by(|left, right| {
        board_order_cmp(task_of(left), task_of(right), configured)
    });
    data.board_order = board_order;

    let mut terminal_order: Vec<usize> = data
        .tasks
        .iter()
        .enumerate()
        .filter(|(_, task)| {
            task.origin == TaskOrigin::Local && task::is_terminal_status(&task.status, config)
        })
        .map(|(index, _)| index)
        .collect();
    terminal_order.sort_by(|left, right| {
        terminal_order_cmp(
            data.events[*left],
            task_of(left),
            data.events[*right],
            task_of(right),
        )
    });
    data.terminal_order = terminal_order;

    let history_order = |archived: bool| -> Vec<usize> {
        let mut order: Vec<usize> = data
            .tasks
            .iter()
            .enumerate()
            .filter(|(_, task)| (task.origin != TaskOrigin::Local) == archived)
            .map(|(index, _)| index)
            .collect();
        order.sort_by(|left, right| {
            history_order_cmp(
                data.events[*left],
                task_of(left),
                data.events[*right],
                task_of(right),
            )
        });
        order
    };
    data.active_history_order = history_order(false);
    data.archived_history_order = history_order(true);

    data.corpus_fingerprint = data
        .tasks
        .iter()
        .zip(data.stamps.iter())
        .map(|(task, stamp)| {
            file_fingerprint(
                task.file_path.as_deref().unwrap_or_else(|| Path::new("")),
                *stamp,
            )
        })
        .fold(0u128, |acc, value| acc.wrapping_add(value));

    data.counters = count_active_entries(data, configured, config);
    data.config_fingerprint = config_fingerprint(configured, config);
}

/// Active counters by the summary's counting rules (mirrors
/// `board_summary::count_active_tasks` over the loader-ordered
/// active rows): status buckets in configured order, assignee
/// facets in first-seen order over id-sorted rows (name offered
/// even for draft-status rows, count excluding them), label and
/// priority facets in name order, terminal via the project's own
/// configuration, duplicate ids by multiplicity.
fn count_active_entries(
    data: &IndexData,
    configured: &[String],
    config: &BacklogConfig,
) -> ActiveTaskCounters {
    let mut status_buckets: Vec<(String, usize)> = configured
        .iter()
        .map(|status| (status.clone(), 0))
        .collect();
    let mut unknown_statuses: Vec<(String, usize)> = Vec::new();
    let mut assignees: Vec<(String, usize)> = Vec::new();
    let mut labels: HashMap<String, usize> = HashMap::new();
    let mut priorities: HashMap<String, usize> = HashMap::new();
    let mut terminal = 0usize;
    let mut id_counts: HashMap<&str, usize> = HashMap::new();

    let mut ordered: Vec<&Task> = data
        .tasks
        .iter()
        .filter(|task| task.origin == TaskOrigin::Local)
        .collect();
    ordered.sort_by(|left, right| {
        task::compare_task_ids(&left.id, &right.id).then_with(|| {
            let name_of = |task: &Task| {
                task.file_path
                    .as_ref()
                    .and_then(|path| path.file_name())
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            };
            name_of(left).cmp(&name_of(right))
        })
    });

    let active_count = ordered.len();
    for entry_task in ordered {
        *id_counts.entry(entry_task.id.as_str()).or_default() += 1;
        let status = entry_task.status.trim();
        if !status.is_empty() {
            match status_buckets
                .iter_mut()
                .find(|(known, _)| known.trim().eq_ignore_ascii_case(status))
            {
                Some((_, count)) => *count += 1,
                None => match unknown_statuses
                    .iter_mut()
                    .find(|(known, _)| known == status)
                {
                    Some((_, count)) => *count += 1,
                    None => unknown_statuses.push((status.to_string(), 1)),
                },
            }
        }
        if task::is_terminal_status(&entry_task.status, config) {
            terminal += 1;
        }
        let is_draft_status = status.eq_ignore_ascii_case("draft");
        for raw in &entry_task.assignee {
            let name = raw.trim();
            if name.is_empty() {
                continue;
            }
            match assignees.iter_mut().find(|(known, _)| known == name) {
                Some((_, count)) => {
                    if !is_draft_status {
                        *count += 1;
                    }
                }
                None => assignees.push((name.to_string(), usize::from(!is_draft_status))),
            }
        }
        for label in &entry_task.labels {
            let label = label.trim();
            if !label.is_empty() {
                *labels.entry(label.to_string()).or_default() += 1;
            }
        }
        if let Some(priority) = entry_task.priority.as_deref().map(super::normalize_priority) {
            if !priority.is_empty() {
                *priorities.entry(priority).or_default() += 1;
            }
        }
    }

    unknown_statuses.sort_by(|left, right| left.0.cmp(&right.0));
    let mut status_counts = status_buckets;
    status_counts.extend(unknown_statuses);
    let mut label_facets: Vec<(String, usize)> = labels.into_iter().collect();
    label_facets.sort_by(|left, right| left.0.cmp(&right.0));
    let mut priority_facets: Vec<(String, usize)> = priorities.into_iter().collect();
    priority_facets.sort_by(|left, right| left.0.cmp(&right.0));
    let duplicate_ids = id_counts.values().filter(|count| **count > 1).count();

    ActiveTaskCounters {
        active_count,
        status_counts,
        assignee_facets: assignees,
        label_facets,
        priority_facets,
        terminal,
        duplicate_ids,
    }
}

/// Outcome of one freshness pass: the generation now current and
/// the measured cost of this pass in the loaders' split
/// (entries scanned by stat validation, Markdown opens spent,
/// entries served without an open).
pub(crate) struct FreshOutcome {
    /// Snapshot generation after the pass.
    pub generation: u64,
    /// Measured cost of this pass.
    pub stats: TaskCardLoadStats,
}

/// One directory file found by a validation scan.
struct ScannedFile {
    path: PathBuf,
    origin: TaskOrigin,
    stamp: Option<FileStamp370>,
}

/// The shared incremental board index of one served project.
/// See the module contract for design, freshness and budgets.
pub(crate) struct BoardIndex {
    budgets: BoardBudgets,
    metrics: Arc<BoardMetrics>,
    scan_pool: ScanPool,
    data: RwLock<IndexData>,
    /// Snapshot revisions already hashed for (generation,
    /// universe) keys: a warm page reuses its revision instead
    /// of re-hashing every row stamp per request. Keys carry the
    /// generation, so a changed snapshot never hits a stale entry.
    revision_cache: Mutex<HashMap<String, String>>,
    /// Serializes cold builds and diff applications; readers
    /// waiting here re-validate afterwards and never serve a
    /// snapshot a completed pass already superseded.
    build_lock: Mutex<()>,
}

impl BoardIndex {
    /// An index with env-derived budgets and fresh metrics.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::with_budgets(BoardBudgets::from_env(), Arc::new(BoardMetrics::default()))
    }

    /// An index with explicit budgets and metrics (tests,
    /// `doctor --metrics`).
    #[must_use]
    pub(crate) fn with_budgets(budgets: BoardBudgets, metrics: Arc<BoardMetrics>) -> Self {
        Self {
            budgets,
            metrics,
            scan_pool: ScanPool::new(scan_width()),
            data: RwLock::new(IndexData::default()),
            revision_cache: Mutex::new(HashMap::new()),
            build_lock: Mutex::new(()),
        }
    }

    /// Declared budgets of this index.
    #[must_use]
    pub(crate) fn budgets(&self) -> &BoardBudgets {
        &self.budgets
    }

    /// Metrics of this index (latency samples, hit/rebuild and
    /// load counters).
    #[must_use]
    pub(crate) fn metrics(&self) -> &Arc<BoardMetrics> {
        &self.metrics
    }

    /// Runs `f` over the current snapshot under the read lock.
    #[must_use]
    pub(crate) fn with_read<R>(&self, f: impl FnOnce(&IndexData) -> R) -> R {
        let guard = self.data.read().expect("board index lock");
        f(&guard)
    }

    /// Cached snapshot revision for one (generation, universe)
    /// key, when this process already hashed it.
    #[must_use]
    pub(crate) fn cached_revision(&self, key: &str) -> Option<String> {
        self.revision_cache
            .lock()
            .expect("revision cache lock")
            .get(key)
            .cloned()
    }

    /// Stores one computed snapshot revision under its key. The
    /// cache is cleared wholesale past a generous bound so keys
    /// from superseded generations cannot accumulate unboundedly.
    pub(crate) fn store_revision(&self, key: String, revision: String) {
        let mut cache = self.revision_cache.lock().expect("revision cache lock");
        if cache.len() > 4096 {
            cache.clear();
        }
        cache.insert(key, revision);
    }

    /// Read guard of the current snapshot for one board read.
    /// Callers run [`Self::ensure_fresh`] first in the same read.
    #[must_use]
    pub(crate) fn read_snapshot(&self) -> RwLockReadGuard<'_, IndexData> {
        self.data.read().expect("board index lock")
    }

    /// Validates the corpus against the current snapshot and
    /// brings the index current: stamp-diff the three task
    /// directories, reparse only moved files, and rebuild the
    /// derived orders/counters once per changed generation. A
    /// cold index (or one carrying a group load failure) builds
    /// through the directory loaders exactly once per pass.
    ///
    /// Returns the current generation plus this pass's measured
    /// cost. Errors only on a budget breach (see the module
    /// contract); directory load failures ride on the snapshot.
    pub(crate) fn ensure_fresh(
        &self,
        project: &ProjectContext,
        configured: &[String],
        config: &BacklogConfig,
    ) -> Result<FreshOutcome, BoardIndexError> {
        let started = Instant::now();
        let fingerprint = config_fingerprint(configured, config);
        let (scanned, scan_errors) = scan_corpus(project, &self.scan_pool);
        let corpus_entries = scanned.len();
        if corpus_entries > self.budgets.max_entries {
            self.metrics.record_budget_exceeded();
            return Err(BoardIndexError::Budget(self.budget_exceeded(
                "corpus_entries",
                corpus_entries,
                0,
            )));
        }
        // Fast path: built, error-free, same config, stamps equal.
        // (The path-keyed scan map is built only past a miss: on
        // the hot path it would clone and hash every corpus path
        // per request for nothing.)
        {
            let data = self.data.read().expect("board index lock");
            if data.built
                && data.active_error.is_none()
                && data.archived_error.is_none()
                && scan_errors.active.is_none()
                && scan_errors.archived.is_none()
                && data.config_fingerprint == fingerprint
                && snapshot_matches(&data, &scanned)
            {
                let outcome = FreshOutcome {
                    generation: data.generation,
                    stats: TaskCardLoadStats {
                        entries_scanned: corpus_entries,
                        markdown_opens: 0,
                        cache_hits: corpus_entries,
                    },
                };
                drop(data);
                self.metrics.record_index_hit();
                self.metrics.add_load_stats(outcome.stats);
                return self.warm_latency_gate(started, outcome, corpus_entries);
            }
        }

        let _build_guard = self.build_lock.lock().expect("board index build lock");
        // Another pass may have brought the snapshot current while
        // this one waited: re-check before paying any diff work.
        {
            let data = self.data.read().expect("board index lock");
            if data.built
                && data.active_error.is_none()
                && data.archived_error.is_none()
                && scan_errors.active.is_none()
                && scan_errors.archived.is_none()
                && data.config_fingerprint == fingerprint
                && snapshot_matches(&data, &scanned)
            {
                let outcome = FreshOutcome {
                    generation: data.generation,
                    stats: TaskCardLoadStats {
                        entries_scanned: corpus_entries,
                        markdown_opens: 0,
                        cache_hits: corpus_entries,
                    },
                };
                drop(data);
                self.metrics.record_index_hit();
                self.metrics.add_load_stats(outcome.stats);
                return self.warm_latency_gate(started, outcome, corpus_entries);
            }
        }

        let scanned_by_path: HashMap<PathBuf, &ScannedFile> = scanned
            .iter()
            .map(|file| (file.path.clone(), file))
            .collect();
        let was_built = self.data.read().expect("board index lock").built;
        let outcome = if was_built && scan_errors.active.is_none() && scan_errors.archived.is_none()
            && !self.data.read().expect("board index lock").has_group_error()
        {
            self.apply_diff(project, &scanned, &scanned_by_path, configured, config)
        } else {
            self.build_cold(project, &scanned_by_path, configured, config)
        };
        self.metrics.record_rebuild();
        self.metrics.add_load_stats(outcome.stats);
        if was_built {
            self.warm_latency_gate(started, outcome, corpus_entries)
        } else {
            Ok(outcome)
        }
    }

    fn budget_exceeded(
        &self,
        kind: &'static str,
        corpus_entries: usize,
        elapsed_ms: u64,
    ) -> BoardBudgetExceeded {
        BoardBudgetExceeded {
            kind,
            corpus_entries,
            max_entries: self.budgets.max_entries,
            warm_validation_ms: self.budgets.warm_validation_ms,
            elapsed_ms,
            retry_after_secs: self.budgets.retry_after_secs,
        }
    }

    /// Applies the warm latency budget to a completed pass: a
    /// validation that itself blew the budget answers the typed
    /// error for this read (the snapshot it computed stays
    /// published, so the client's retry validates hot). The
    /// budget scales linearly per started 100.000-file block
    /// (see the module contract); at or below 100.000 files it
    /// is exactly `warm_validation_ms`.
    fn warm_latency_gate(
        &self,
        started: Instant,
        outcome: FreshOutcome,
        corpus_entries: usize,
    ) -> Result<FreshOutcome, BoardIndexError> {
        let elapsed = started.elapsed();
        let elapsed_ms = elapsed.as_millis() as u64;
        let blocks = ((corpus_entries + 99_999) / 100_000).max(1) as u64;
        let budget_ms = self.budgets.warm_validation_ms * blocks;
        // Nanosecond comparison: a zero budget must trip on any
        // real validation, not on whole-millisecond truncation.
        if elapsed.as_nanos() > u128::from(budget_ms) * 1_000_000 {
            self.metrics.record_budget_exceeded();
            return Err(BoardIndexError::Budget(self.budget_exceeded(
                "warm_validation_latency",
                corpus_entries,
                elapsed_ms,
            )));
        }
        Ok(outcome)
    }

    /// Cold build through the directory loaders (the exact
    /// CardLight field sets and error strings the per-request
    /// loads produced), stamped from the validation scan.
    fn build_cold(
        &self,
        project: &ProjectContext,
        scanned_by_path: &HashMap<PathBuf, &ScannedFile>,
        configured: &[String],
        config: &BacklogConfig,
    ) -> FreshOutcome {
        let mut stats = TaskCardLoadStats::default();
        // Adopt the loaders' own Vec<Task> buffers whole: copying
        // every row into a second Vec would double the corpus
        // heap at build peak (RSS is a declared budget).
        let mut tasks: Vec<Task> = Vec::new();
        let mut active_error: Option<String> = None;
        let mut archived_error: Option<String> = None;
        match task::load_tasks_card_light(project) {
            Ok((loaded, load_stats)) => {
                stats.absorb(load_stats);
                tasks = loaded;
            }
            Err(error) => active_error = Some(error.to_string()),
        }
        match task::load_archived_tasks_card_light(project) {
            Ok((mut loaded, load_stats)) => {
                stats.absorb(load_stats);
                tasks.append(&mut loaded);
            }
            Err(error) => archived_error = Some(error.to_string()),
        }
        let mut stamps: Vec<FileStamp370> = Vec::with_capacity(tasks.len());
        let mut events: Vec<Option<i128>> = Vec::with_capacity(tasks.len());
        for task in &mut tasks {
            if task.file_path.is_none() {
                task.file_path = Some(PathBuf::from(format!("__unfiled_{}", task.id)));
            }
            let path = task.file_path.as_deref().unwrap_or_else(|| Path::new(""));
            stamps.push(
                scanned_by_path
                    .get(path)
                    .and_then(|file| file.stamp)
                    .or_else(|| stamp_of(path))
                    .unwrap_or_default(),
            );
            events.push(crate::query_core::history_event(task).0);
        }
        let mut data = self.data.write().expect("board index lock");
        let generation = data.generation + 1;
        *data = IndexData {
            built: true,
            generation,
            config_fingerprint: String::new(),
            tasks,
            stamps,
            events,
            sorted_paths: Vec::new(),
            corpus_fingerprint: 0,
            board_order: Vec::new(),
            terminal_order: Vec::new(),
            active_history_order: Vec::new(),
            archived_history_order: Vec::new(),
            counters: ActiveTaskCounters::default(),
            active_error,
            archived_error,
        };
        rebuild_derived(&mut data, configured, config);
        FreshOutcome {
            generation,
            stats,
        }
    }

    /// Incremental diff application over a built, error-free
    /// snapshot: reparse moved files only, drop vanished ones,
    /// rebuild the derived state once.
    fn apply_diff(
        &self,
        _project: &ProjectContext,
        scanned: &[ScannedFile],
        scanned_by_path: &HashMap<PathBuf, &ScannedFile>,
        configured: &[String],
        config: &BacklogConfig,
    ) -> FreshOutcome {
        let changed: Vec<&ScannedFile> = {
            let data = self.data.read().expect("board index lock");
            scanned
                .iter()
                .filter(|file| match data.position_of(&file.path) {
                    Some(index) => {
                        data.stamps[index] != file.stamp.unwrap_or_default()
                            || file.stamp.is_none()
                    }
                    None => true,
                })
                .collect()
        };
        let config_only = {
            let data = self.data.read().expect("board index lock");
            changed.is_empty()
                && data.config_fingerprint != config_fingerprint(configured, config)
        };
        let parsed = parallel_map(&changed, |file| {
            let result = task::parse_task_file_card_light(&file.path, file.origin)
                .map_err(|error| error.to_string());
            (file.path.clone(), file.origin, file.stamp, result)
        });

        let mut data = self.data.write().expect("board index lock");
        let scanned_paths: std::collections::HashSet<&PathBuf> =
            scanned_by_path.keys().collect();
        let mut drop_paths: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        for (path, _, _, result) in &parsed {
            // Failed, skipped and replaced rows all leave their old
            // slot; replacements are appended below (entry order is
            // not load-bearing: orders and counters re-derive).
            drop_paths.insert(path.clone());
            let _ = result;
        }
        // In-place compaction across the parallel vectors (rows
        // move by take, never clone; buffers keep their capacity).
        let mut write = 0usize;
        for read in 0..data.tasks.len() {
            let keep = data.tasks[read]
                .file_path
                .as_ref()
                .is_some_and(|path| {
                    scanned_paths.contains(path) && !drop_paths.contains(path)
                });
            if keep {
                if write != read {
                    data.tasks[write] = std::mem::take(&mut data.tasks[read]);
                    data.stamps[write] = data.stamps[read];
                    data.events[write] = data.events[read];
                }
                write += 1;
            }
        }
        data.tasks.truncate(write);
        data.stamps.truncate(write);
        data.events.truncate(write);
        // Parse failures name their group, like the loaders'
        // whole-load errors did: the row is gone from the index
        // and the snapshot carries the failure until a later pass
        // rebuilds the group cleanly (apply_diff only runs over an
        // error-free snapshot, so no clearing is needed here).
        for (_, origin, _, result) in &parsed {
            if let Err(message) = result {
                let slot = if *origin == TaskOrigin::Local {
                    &mut data.active_error
                } else {
                    &mut data.archived_error
                };
                *slot = Some(message.clone());
            }
        }
        for (path, _, stamp, result) in parsed {
            if let Ok(Some(task)) = result {
                let stamp = stamp.unwrap_or_else(|| stamp_of(&path).unwrap_or_default());
                let event = crate::query_core::history_event(&task).0;
                data.tasks.push(task);
                data.stamps.push(stamp);
                data.events.push(event);
            }
        }
        let _ = config_only;
        data.generation += 1;
        rebuild_derived(&mut data, configured, config);
        let generation = data.generation;
        let opens = changed.len();
        FreshOutcome {
            generation,
            stats: TaskCardLoadStats {
                entries_scanned: scanned.len(),
                markdown_opens: opens,
                cache_hits: scanned.len().saturating_sub(opens),
            },
        }
    }
}

impl IndexData {
    fn has_group_error(&self) -> bool {
        self.active_error.is_some() || self.archived_error.is_some()
    }
}

fn mix64(mut value: u64) -> u64 {
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

/// Per-file fingerprint mixer: FNV-1a over the path bytes seeded
/// with every stamp field, finished with splitmix64 rounds into
/// two independent halves.
fn file_fingerprint(path: &Path, stamp: FileStamp370) -> u128 {
    #[cfg(unix)]
    let bytes: &[u8] = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes()
    };
    #[cfg(not(unix))]
    let owned = path.to_string_lossy().into_owned();
    #[cfg(not(unix))]
    let bytes: &[u8] = owned.as_bytes();
    let mut h1 = 0xcbf2_9ce4_8422_2325u64
        ^ stamp.size.wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ stamp.inode.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let mut h2 = 0x8422_2325_cbf2_9ce4u64
        ^ (stamp.secs as u64).wrapping_mul(0x94d0_49bb_1331_11eb)
        ^ ((stamp.nanos as u64) << 21)
        ^ ((stamp.mode as u64) << 40);
    for &byte in bytes {
        h1 = (h1 ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        h2 = (h2 ^ u64::from(byte).rotate_left(23)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    ((mix64(h1) as u128) << 64) | u128::from(mix64(h2))
}

/// Whether the scan describes exactly the indexed corpus: same
/// file count and same order-independent (path, stamp)
/// fingerprint. A missing stamp (file vanished mid-scan) never
/// matches. Set equality here is fingerprint equality — sound
/// under the same stamp limit the exact compare declared (two
/// distinct files cannot share a stamp: the inode differs), and
/// computed sequentially over the scan with no sort, no path
/// hashing maps and no random row access on the hot path.
fn snapshot_matches(data: &IndexData, scanned: &[ScannedFile]) -> bool {
    if data.tasks.len() != scanned.len() {
        return false;
    }
    let mut fingerprint = 0u128;
    for file in scanned {
        let Some(stamp) = file.stamp else {
            return false;
        };
        fingerprint = fingerprint.wrapping_add(file_fingerprint(&file.path, stamp));
    }
    fingerprint == data.corpus_fingerprint
}

/// One listed corpus file awaiting its stamp: its file name
/// (cloned once at listing), its directory and its origin group.
type ListedFile = (std::ffi::OsString, PathBuf, TaskOrigin);

fn scan_one(item: &ListedFile) -> ScannedFile {
    let (name, dir, origin) = item;
    let path = dir.join(name);
    ScannedFile {
        stamp: stamp_of(&path),
        path,
        origin: *origin,
    }
}

struct ScanJob {
    listed: Arc<[ListedFile]>,
    range: std::ops::Range<usize>,
    reply: std::sync::mpsc::Sender<Vec<ScannedFile>>,
}

/// Persistent worker pool for validation scans: statting is
/// syscall-latency-bound, so the fan-out is wide (16), but the
/// threads are spawned once per index and reused across every
/// validation. Ephemeral scoped threads per request otherwise
/// sprawl allocator arenas across hundreds of warm reads and
/// inflate peak RSS far past the live index size (a declared
/// budget). Dropping the pool closes the channel and joins the
/// workers.
pub(crate) struct ScanPool {
    sender: Option<std::sync::mpsc::Sender<ScanJob>>,
    workers: Vec<std::thread::JoinHandle<()>>,
    width: usize,
}

impl ScanPool {
    fn new(width: usize) -> Self {
        let (sender, receiver) = std::sync::mpsc::channel::<ScanJob>();
        let receiver = Arc::new(Mutex::new(receiver));
        let mut workers = Vec::with_capacity(width);
        for _ in 0..width {
            let receiver = Arc::clone(&receiver);
            workers.push(std::thread::spawn(move || loop {
                let job = {
                    let guard = receiver.lock().unwrap_or_else(|poison| poison.into_inner());
                    guard.recv()
                };
                match job {
                    Ok(job) => {
                        let mut out = Vec::with_capacity(job.range.len());
                        for item in &job.listed[job.range.clone()] {
                            out.push(scan_one(item));
                        }
                        let _ = job.reply.send(out);
                    }
                    Err(_) => break,
                }
            }));
        }
        Self {
            sender: Some(sender),
            workers,
            width,
        }
    }

    /// Stamps every listed file, preserving listing order. A
    /// chunk whose worker died (or a short listing) falls back
    /// to scanning sequentially on the caller thread.
    fn map(&self, listed: Arc<[ListedFile]>) -> Vec<ScannedFile> {
        if listed.is_empty() {
            return Vec::new();
        }
        if listed.len() < 64 || self.width == 0 {
            return listed.iter().map(scan_one).collect();
        }
        let chunks = self.width.min(listed.len());
        let chunk_size = listed.len().div_ceil(chunks);
        let mut receivers: Vec<Option<std::sync::mpsc::Receiver<Vec<ScannedFile>>>> = Vec::new();
        let mut ranges: Vec<std::ops::Range<usize>> = Vec::new();
        for start in (0..listed.len()).step_by(chunk_size) {
            let range = start..(start + chunk_size).min(listed.len());
            let (reply_tx, reply_rx) = std::sync::mpsc::channel();
            let sent = self.sender.as_ref().is_some_and(|sender| {
                sender
                    .send(ScanJob {
                        listed: Arc::clone(&listed),
                        range: range.clone(),
                        reply: reply_tx,
                    })
                    .is_ok()
            });
            receivers.push(if sent { Some(reply_rx) } else { None });
            ranges.push(range);
        }
        let mut out = Vec::with_capacity(listed.len());
        for (range, receiver) in ranges.into_iter().zip(receivers) {
            match receiver.and_then(|receiver| receiver.recv().ok()) {
                Some(mut part) => out.append(&mut part),
                None => out.extend(listed[range].iter().map(scan_one)),
            }
        }
        out
    }
}

impl Drop for ScanPool {
    fn drop(&mut self) {
        drop(self.sender.take());
        for handle in std::mem::take(&mut self.workers) {
            let _ = handle.join();
        }
    }
}

fn scan_width() -> usize {
    std::thread::available_parallelism()
        .map(|count| count.get())
        .unwrap_or(1)
        .min(16)
        .max(1)
}

/// Per-group scan failures (directory unreadable), by summary
/// source name.
struct ScanErrors {
    active: Option<String>,
    archived: Option<String>,
}

/// Lists the three corpus directories and stats every Markdown
/// file (persistent pool, no opens). A missing directory is an
/// empty group, like the loaders; an unreadable one is a group
/// error.
fn scan_corpus(project: &ProjectContext, pool: &ScanPool) -> (Vec<ScannedFile>, ScanErrors) {
    let dirs: [(PathBuf, TaskOrigin); 3] = [
        (project.tasks_dir(), TaskOrigin::Local),
        (project.archived_tasks_dir(), TaskOrigin::Archive),
        (project.backlog_path.join("completed"), TaskOrigin::Legacy),
    ];
    let mut errors = ScanErrors {
        active: None,
        archived: None,
    };
    // Clone each entry's name once here (the extension filter
    // needs it); joining paths and statting fan out to the pool.
    let mut listed: Vec<ListedFile> = Vec::new();
    for (dir, origin) in dirs {
        if !dir.is_dir() {
            continue;
        }
        match std::fs::read_dir(&dir) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    if Path::new(&name).extension().is_some_and(|ext| ext == "md") {
                        listed.push((name, dir.clone(), origin));
                    }
                }
            }
            Err(error) => {
                let slot = if origin == TaskOrigin::Local {
                    &mut errors.active
                } else {
                    &mut errors.archived
                };
                if slot.is_none() {
                    *slot = Some(error.to_string());
                }
            }
        }
    }
    let scanned = pool.map(Arc::from(listed));
    (scanned, errors)
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex, OnceLock};

    use axum::extract::Extension;
    use hodei_authz::VerifiedContext;
    use hodei_boards_backlog::project::ProjectContext;
    use hodei_boards_backlog::task::{
        load_archived_tasks_card_light, load_tasks_card_light,
    };

    use super::super::board_cards::{read_board_cards, read_history_tasks};
    use super::{BoardBudgets, BoardIndex, BoardMetrics};
    use crate::interfaces::local_api::{LocalApiState, DEFAULT_HOSTNAME};
    use crate::query_core::{
        board_cards_page, history_tasks_page, BoardCardsRequest, HistoryScope,
        HistoryTasksRequest, QueryIdentity,
    };

    const CONFIG: &str = "project_name: \"Index Fixture\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/true'\nauto_open_browser: false\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

    fn env_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn fixture(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "hodei-boards-hdb370-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default()
        ));
        let backlog = root.join("backlog");
        for dir in ["tasks", "drafts", "archive/tasks", "completed", ".locks"] {
            std::fs::create_dir_all(backlog.join(dir)).expect("fixture dir");
        }
        std::fs::write(backlog.join("config.yml"), CONFIG).expect("config");
        root
    }

    fn write_task(root: &Path, subdir: &str, file_name: &str, content: &str) {
        std::fs::write(root.join("backlog").join(subdir).join(file_name), content)
            .expect("task file");
    }

    fn task_text(
        id: &str,
        title: &str,
        status: &str,
        ordinal: Option<i64>,
        completed_at: Option<&str>,
        archived_at: Option<&str>,
    ) -> String {
        let mut text = format!(
            "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: [ana]\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: [backend]\ndependencies: []\npriority: medium\n"
        );
        if let Some(ordinal) = ordinal {
            text.push_str(&format!("ordinal: {ordinal}\n"));
        }
        if let Some(stamp) = completed_at {
            text.push_str(&format!("completed_at: '{stamp}'\ncompleted_at_origin: shared-write\n"));
        }
        if let Some(stamp) = archived_at {
            text.push_str(&format!("archived_at: '{stamp}'\narchived_at_origin: shared-write\n"));
        }
        text.push_str("---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n\n- [ ] One\n");
        text
    }

    fn state_for(root: &Path) -> LocalApiState {
        let project = ProjectContext::open(root).expect("project");
        LocalApiState::new(project, DEFAULT_HOSTNAME, IpAddr::V4(Ipv4Addr::LOCALHOST))
    }

    fn no_context() -> Option<Extension<VerifiedContext>> {
        None
    }

    fn board_request(status: Option<&str>, limit: usize, after: Option<String>) -> BoardCardsRequest {
        BoardCardsRequest {
            status_id: status.map(str::to_string),
            limit,
            after,
        }
    }

    fn history_request(scope: HistoryScope, limit: usize, after: Option<String>) -> HistoryTasksRequest {
        HistoryTasksRequest {
            scope,
            from: None,
            until: None,
            q: None,
            assignee: None,
            tag: None,
            milestone: None,
            unknown_date: false,
            tz_offset_minutes: 0,
            limit,
            after,
        }
    }

    fn titles(read: &super::super::board_cards::CardPageRead) -> Vec<String> {
        read.items.iter().map(|item| item.title.clone()).collect()
    }

    /// Human edits, additions and deletions are reflected in the
    /// next read; a warm read opens no Markdown at all.
    #[test]
    fn human_edit_add_and_delete_reflected_next_read() {
        let root = fixture("edit");
        write_task(&root, "tasks", "task-1 - Alpha.md", &task_text("TASK-1", "Alpha", "To Do", Some(1), None, None));
        write_task(&root, "tasks", "task-2 - Done one.md", &task_text("TASK-2", "Done one", "Done", Some(2), Some("2026-01-02T00:00:00Z"), None));
        let state = state_for(&root);
        let first = read_board_cards(&state, &no_context(), &board_request(None, 20, None))
            .expect("first read");
        assert_eq!(first.total_visible, 2);
        let warm = read_board_cards(&state, &no_context(), &board_request(None, 20, None))
            .expect("warm read");
        assert_eq!(warm.load_stats.markdown_opens, 0, "warm validation opens nothing");
        assert_eq!(warm.load_stats.entries_scanned, 2);

        // Human edit (longer title moves size+mtime): next read.
        write_task(&root, "tasks", "task-1 - Alpha.md", &task_text("TASK-1", "Alpha edited by a human", "In Progress", Some(1), None, None));
        let edited = read_board_cards(&state, &no_context(), &board_request(Some("In Progress"), 20, None))
            .expect("read after edit");
        assert_eq!(titles(&edited), ["Alpha edited by a human"]);
        assert_eq!(edited.load_stats.markdown_opens, 1, "only the moved file reparses");

        write_task(&root, "tasks", "task-3 - New.md", &task_text("TASK-3", "New", "To Do", Some(3), None, None));
        let added = read_board_cards(&state, &no_context(), &board_request(None, 20, None))
            .expect("read after add");
        assert_eq!(added.total_visible, 3);

        std::fs::remove_file(root.join("backlog/tasks/task-2 - Done one.md")).expect("delete");
        let deleted = read_board_cards(&state, &no_context(), &board_request(Some("Done"), 20, None))
            .expect("read after delete");
        assert_eq!(deleted.total_visible, 0);
        assert!(deleted.items.is_empty());
        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Indexed pages are byte-identical to the loading core's:
    /// same ids in the same order, same totals, same cursors,
    /// same snapshot revisions (v3 parity, HDB-362).
    #[test]
    fn indexed_pages_match_loading_core() {
        let root = fixture("parity");
        write_task(&root, "tasks", "task-1 - T1.md", &task_text("TASK-1", "T1", "To Do", Some(3), None, None));
        write_task(&root, "tasks", "task-2 - T2.md", &task_text("TASK-2", "T2", "To Do", Some(1), None, None));
        write_task(&root, "tasks", "task-3 - T3.md", &task_text("TASK-3", "T3", "In Progress", Some(2), None, None));
        write_task(&root, "tasks", "task-4 - T4.md", &task_text("TASK-4", "T4", "Done", None, Some("2026-01-03T00:00:00Z"), None));
        write_task(&root, "tasks", "task-5 - T5.md", &task_text("TASK-5", "T5", "Done", None, Some("2026-01-05T00:00:00Z"), None));
        write_task(&root, "archive/tasks", "task-6 - T6.md", &task_text("TASK-6", "T6", "Done", None, Some("2026-01-04T00:00:00Z"), Some("2026-01-06T00:00:00Z")));
        write_task(&root, "completed", "task-7 - T7.md", &task_text("TASK-7", "T7", "Done", None, None, None));
        let state = state_for(&root);
        let project = ProjectContext::open(&root).expect("project");
        let configured = crate::query_core::configured_statuses(&project.config);
        let canonical = std::fs::canonicalize(&project.root)
            .unwrap_or_else(|_| project.root.clone())
            .to_string_lossy()
            .into_owned();
        let identity = QueryIdentity {
            project_id: String::new(),
            root: canonical,
            source: "local".to_string(),
            principal: "local".to_string(),
        };
        let (active, _) = load_tasks_card_light(&project).expect("active load");
        let (archived, _) = load_archived_tasks_card_light(&project).expect("archived load");

        let key = |items: &[crate::query_core::CoreCard]| -> Vec<(String, Option<String>)> {
            items.iter().map(|card| (card.task.id.clone(), card.event_time.clone())).collect()
        };
        let page_key = |read: &super::super::board_cards::CardPageRead| -> (Vec<String>, usize, Option<String>, String, bool) {
            (
                read.items.iter().map(|item| item.id.clone()).collect(),
                read.total_visible,
                read.next_cursor.clone(),
                read.snapshot_revision.clone(),
                read.reanchored,
            )
        };

        for status in [None, Some("To Do"), Some("In Progress"), Some("Done")] {
            let request = board_request(status, 2, None);
            let indexed = read_board_cards(&state, &no_context(), &request).expect("indexed board");
            let loaded = board_cards_page(
                active.clone(),
                &configured,
                &project.config,
                &identity,
                &request,
            )
            .expect("loading board");
            let (ids, total, cursor, revision, reanchored) = page_key(&indexed);
            assert_eq!(ids, key(&loaded.items).iter().map(|(id, _)| id.clone()).collect::<Vec<_>>());
            assert_eq!(total, loaded.total_visible);
            assert_eq!(cursor, loaded.next_cursor, "cursor parity for {status:?}");
            assert_eq!(revision, loaded.snapshot_revision, "revision parity for {status:?}");
            assert_eq!(reanchored, loaded.reanchored);
            if let Some(cursor) = indexed.next_cursor.clone() {
                let second = board_request(status, 2, Some(cursor));
                let indexed2 = read_board_cards(&state, &no_context(), &second).expect("indexed page 2");
                let loaded2 = board_cards_page(active.clone(), &configured, &project.config, &identity, &second)
                    .expect("loading page 2");
                assert_eq!(page_key(&indexed2).0, key(&loaded2.items).iter().map(|(id, _)| id.clone()).collect::<Vec<_>>());
                assert_eq!(indexed2.next_cursor, loaded2.next_cursor);
                assert_eq!(indexed2.snapshot_revision, loaded2.snapshot_revision);
            }
        }

        let mut ranged = history_request(HistoryScope::All, 2, None);
        let mut unknown = history_request(HistoryScope::All, 20, None);
        unknown.unknown_date = true;
        let mut queried = history_request(HistoryScope::All, 20, None);
        queried.q = Some("t1".to_string());
        let mut windowed = history_request(HistoryScope::All, 20, None);
        windowed.from = Some("2026-01-01".to_string());
        windowed.until = Some("2026-01-04".to_string());
        for request in [
            history_request(HistoryScope::All, 2, None),
            history_request(HistoryScope::Completed, 20, None),
            history_request(HistoryScope::Archived, 20, None),
            ranged.clone(),
            unknown,
            queried,
            windowed,
        ] {
            let indexed = read_history_tasks(&state, &no_context(), &request).expect("indexed history");
            let loaded = history_tasks_page(
                active.clone(),
                archived.clone(),
                &configured,
                &project.config,
                &identity,
                &request,
            )
            .expect("loading history");
            let (ids, total, cursor, revision, reanchored) = page_key(&indexed);
            assert_eq!(ids, key(&loaded.items).iter().map(|(id, _)| id.clone()).collect::<Vec<_>>());
            assert_eq!(total, loaded.total_visible);
            assert_eq!(cursor, loaded.next_cursor, "history cursor parity scope={:?}", request.scope);
            assert_eq!(revision, loaded.snapshot_revision, "history revision parity scope={:?}", request.scope);
            assert_eq!(reanchored, loaded.reanchored);
        }
        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Deleting the on-disk cache regenerates everything from
    /// Markdown: a fresh index over an empty cache dir serves the
    /// same rows, and the warm index keeps serving after the wipe.
    #[test]
    fn deleted_disk_cache_regenerates_without_loss() {
        let _lock = env_lock().lock().expect("env lock");
        let root = fixture("cachewipe");
        write_task(&root, "tasks", "task-1 - Keep.md", &task_text("TASK-1", "Keep me", "To Do", Some(1), None, None));
        write_task(&root, "tasks", "task-2 - Keep2.md", &task_text("TASK-2", "Keep two", "To Do", Some(2), None, None));
        let cache_dir = root.join("disk-cache");
        std::fs::create_dir_all(&cache_dir).expect("cache dir");
        std::env::set_var("HODEI_BOARDS_CACHE_DIR", &cache_dir);
        std::env::remove_var("HODEI_BOARDS_NO_CACHE");
        let state = state_for(&root);
        let first = read_board_cards(&state, &no_context(), &board_request(None, 20, None))
            .expect("read with cold disk cache");
        assert_eq!(first.total_visible, 2);
        // Wipe whatever the loaders cached on disk.
        for entry in std::fs::read_dir(&cache_dir).expect("cache listing").flatten() {
            let _ = std::fs::remove_file(entry.path());
        }
        let warm = read_board_cards(&state, &no_context(), &board_request(None, 20, None))
            .expect("warm read after wipe");
        assert_eq!(warm.total_visible, 2);
        drop(state);
        let fresh_state = state_for(&root);
        let rebuilt = read_board_cards(&fresh_state, &no_context(), &board_request(None, 20, None))
            .expect("read after regeneration");
        assert_eq!(titles(&rebuilt), titles(&first));
        assert_eq!(rebuilt.snapshot_revision, first.snapshot_revision);
        drop(fresh_state);
        std::env::remove_var("HODEI_BOARDS_CACHE_DIR");
        std::fs::remove_dir_all(&root).ok();
    }

    /// Metrics exposition carries corpus, latency and cache
    /// counters coherent with the reads — and no task content.
    #[test]
    fn metrics_render_counts_without_content() {
        let root = fixture("metrics");
        write_task(&root, "tasks", "task-1 - SecretTitle.md", &task_text("TASK-1", "SecretTitleShouldNotAppear", "To Do", Some(1), None, None));
        let state = state_for(&root);
        let _ = read_board_cards(&state, &no_context(), &board_request(None, 20, None)).expect("read");
        let index = &state.board_index;
        let (corpus, generation) = index.with_read(|data| (data.corpus_entries(), data.generation()));
        let text = index
            .metrics()
            .render_board_metrics(corpus, generation, index.budgets());
        assert!(text.contains("hodei_boards_corpus_entries 1"), "{text}");
        assert!(text.contains("hodei_boards_board_latency_ms_p95{endpoint=\"board_cards\"}"), "{text}");
        assert!(text.contains("hodei_boards_cache_hits_total"), "{text}");
        assert!(!text.contains("SecretTitleShouldNotAppear"));
        assert!(!text.contains("TASK-1"));
        drop(state);
        std::fs::remove_dir_all(&root).ok();
    }

    /// Explicit budgets replace the env-derived ones (the seam
    /// the degradation tests in `board_cards` drive).
    #[test]
    fn explicit_budgets_are_kept() {
        let budgets = BoardBudgets {
            max_entries: 7,
            warm_validation_ms: 11,
            retry_after_secs: 3,
        };
        let index = BoardIndex::with_budgets(budgets, Arc::new(BoardMetrics::default()));
        assert_eq!(*index.budgets(), budgets);
    }
}
