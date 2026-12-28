//! HDB-111 reproducible cost baseline for next-work selection,
//! extended by HDB-146 to complete `next`/`why` commands measured
//! with several agents.
//!
//! Per corpus size this measures, each under its own external
//! (end-to-end) clock: the pure report crossing
//! (`build_next_candidates`, an index crossing only — never
//! extrapolated to a whole command), ranking, collection/preview
//! (`preview_next`, split into claim reads, task-revision reads
//! and pure eligibility), the complete read-only commands
//! (`load_all_tasks` from disk and `why_task` over the corpus),
//! and `claim_next` in the success, contention and resumption
//! scenarios. The separated observation HDB-146 asks for maps to
//! the instrumentation phases as follows: reading =
//! `load_all_tasks` plus the `claim_read`/`task_revision` phases,
//! impact = `eligibility_pure` (dependency resolution and
//! dependents impact), ranking = `rank`, confirmation =
//! `claim_attempt` (live revalidation inside the authority).
//! Capsule delivery stays its own phase and is never folded into
//! confirmation.
//!
//! Three regimes are kept apart and never pooled: preparation
//! (fixture writes/build and per-repetition scenario setup, timed
//! but excluded from every external clock), `hot` (in-process
//! repetitions after warmup) and `cold_process` (fresh worker
//! subprocesses on their first touch, with no warmup). A true
//! page-cache-cold measurement is NOT_RUN here: purging OS caches
//! needs privileges this harness does not take, so `cold_process`
//! claims only process-cold first-touch, never cache-cold.
//!
//! `--processes N` additionally races N fresh worker subprocesses
//! (`agent-0`…`agent-{N-1}`) against one shared claim store per
//! wave: workers load, explain and preview concurrently, wait at
//! a barrier, then claim simultaneously. The parent verifies the
//! race outcome against the single-agent baseline selection from
//! the same fixture: every claimed task belongs to the baseline
//! ranked-eligible set and no two agents hold the same task
//! (exclusivity). Waves repeat `--repetitions` times; the
//! per-agent claim spans and the wave wall clock (go signal to
//! last join) are summarised separately from the hot rows.
//!
//! Every sample also records process resources: CPU time delta
//! (`/proc/self/stat` utime+stime, `getconf CLK_TCK`), resident set at sample end
//! (`/proc/self/status` VmRSS) and block and syscall I/O deltas
//! (`/proc/self/io` read_bytes/write_bytes plus rchar/wchar). Where the OS does not
//! expose them the fields are null/`NOT_RUN` with the cause in
//! `resources_status`; nothing is estimated. Fixture garbage
//! collection (resetting claim records and pre-claiming scenario
//! reservations) always runs outside the measured tranche.
//! Compilation is likewise separate: build first, then run the
//! produced binary.
//!
//! Reproduction (from the repository root):
//!
//! ```text
//! cargo build --offline --release --example next_claim_cost
//! bin="$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/release/examples/next_claim_cost"
//! "$bin" --sizes 100,1000,10000 --repetitions 11 --warmup 1 --seed 111111 --processes 1
//! "$bin" --sizes 100,1000,10000 --repetitions 11 --warmup 1 --seed 111111 --processes 20
//! ```
//!
//! Percentiles use linear interpolation between closest ranks
//! (type 7) over the measured repetitions, so p95 stays defined
//! for small repetition counts. Corpus shape, deterministic for a given
//! `(size, seed)`: splitmix64-derived priorities (high/medium/
//! low/absent), a shuffled distinct ordinal per task, roughly one
//! in eight tasks `Done`, and every 16th task depending on its
//! predecessor. The header of every run records the embedded git
//! revision, cargo profile, seed and arguments, so a baseline row
//! is traceable to the exact build that produced it.

#![recursion_limit = "256"]

use std::cell::RefCell;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

use hodei_boards::build_info::{BUILD_PROFILE, GIT_REVISION};
use hodei_boards::task_claims::{
    build_next_candidates, build_next_candidates_with_instrumentation, claim_next,
    claim_next_with_instrumentation, claim_task, preview_next, preview_next_with_instrumentation,
    rank_next_candidates, rank_next_candidates_with_instrumentation, why_task, NextCandidate,
    NextClaimOutcome, NextInstrumentation,
};
use hodei_boards_backlog::claims::{
    explain_eligibility, AuthorizationVerdict, ClaimLookup, EligibilityInput, EligibilityReport,
};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{load_all_tasks, Task};
use hodei_boards_core::{DEFAULT_BUDGET_BYTES, PROVIDER_COMPATIBLE_FILE};

const NOW: i64 = 1_800_000_000;
const TTL: i64 = 3_600;
const DEFAULT_SEED: u64 = 111_111;
const CORPUS_DESCRIPTION: &str = "splitmix64 priorities high/medium/low/absent, shuffled distinct ordinals, ~1/8 Done, every 16th task depends on its predecessor; contention = top-3 pre-held by bob, resumption = top-1 pre-held by alice";

const USAGE: &str = "Usage: next_claim_cost [options]\n\nOptions:\n  --sizes <csv>        Corpus sizes (default 100,1000,10000)\n  --repetitions <n>    Measured repetitions per row, >= 1 (default 11)\n  --warmup <n>         Unmeasured warmup runs per row (default 1)\n  --seed <n>           Corpus seed (default 111111)\n  --processes <n>      Concurrent worker agents in the race tranche, >= 1 (default 1)\n  --json               Emit one JSON object instead of text rows\n  -h, --help           Print this help and exit\n";

/// Deadline for a worker wave to reach the barrier or for a
/// worker to see the go signal; generous for the largest corpus
/// on a loaded machine, bounded so a wedged worker fails loudly.
const BARRIER_TIMEOUT: Duration = Duration::from_secs(300);

/// Resource fields are read from Linux `/proc`;
/// elsewhere every resource field stays NOT_RUN.
const RESOURCES_NOT_RUN: &str =
    "not_run: process resources unavailable from this OS (/proc required)";

enum AppError {
    Usage(String),
    Failure(String),
}

impl From<String> for AppError {
    fn from(message: String) -> Self {
        AppError::Failure(message)
    }
}

type AppResult<T> = Result<T, AppError>;

#[derive(Debug)]
struct Cli {
    sizes: Vec<usize>,
    repetitions: usize,
    warmup: usize,
    seed: u64,
    processes: usize,
    json: bool,
}

fn parse_usize(flag: &str, value: &str) -> AppResult<usize> {
    value.trim().parse::<usize>().map_err(|_| {
        AppError::Usage(format!(
            "{flag} expects a non-negative integer, got '{value}'"
        ))
    })
}

fn parse_args(args: &[String]) -> AppResult<Cli> {
    let mut cli = Cli {
        sizes: vec![100, 1_000, 10_000],
        repetitions: 11,
        warmup: 1,
        seed: DEFAULT_SEED,
        processes: 1,
        json: false,
    };
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let take_value = |flag: &str, index: &mut usize| -> AppResult<String> {
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or_else(|| AppError::Usage(format!("{flag} expects a value")))
        };
        match arg.as_str() {
            "--sizes" => {
                let value = take_value("--sizes", &mut index)?;
                let mut sizes = Vec::new();
                for part in value.split(',') {
                    let size = parse_usize("--sizes", part)?;
                    if size == 0 {
                        return Err(AppError::Usage(
                            "--sizes entries must be positive".to_string(),
                        ));
                    }
                    sizes.push(size);
                }
                if sizes.is_empty() {
                    return Err(AppError::Usage(
                        "--sizes expects at least one size".to_string(),
                    ));
                }
                cli.sizes = sizes;
            }
            "--repetitions" => {
                let value = take_value("--repetitions", &mut index)?;
                cli.repetitions = parse_usize("--repetitions", &value)?;
                if cli.repetitions == 0 {
                    return Err(AppError::Usage(
                        "--repetitions must be at least 1".to_string(),
                    ));
                }
            }
            "--warmup" => {
                let value = take_value("--warmup", &mut index)?;
                cli.warmup = parse_usize("--warmup", &value)?;
            }
            "--seed" => {
                let value = take_value("--seed", &mut index)?;
                cli.seed = value.trim().parse::<u64>().map_err(|_| {
                    AppError::Usage(format!("--seed expects an unsigned integer, got '{value}'"))
                })?;
            }
            "--processes" => {
                let value = take_value("--processes", &mut index)?;
                cli.processes = parse_usize("--processes", &value)?;
                if cli.processes == 0 {
                    return Err(AppError::Usage(
                        "--processes must be at least 1".to_string(),
                    ));
                }
            }
            "--json" => cli.json = true,
            other => {
                return Err(AppError::Usage(format!("unknown argument '{other}'")));
            }
        }
        index += 1;
    }
    Ok(cli)
}

/// Parses `VmRSS` (KiB) out of `/proc/self/status` content.
fn parse_vm_rss_kib(status: &str) -> Option<u64> {
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest.trim().strip_suffix("kB")?.trim().parse().ok();
        }
    }
    None
}

/// Parses `(read_bytes, write_bytes, rchar, wchar)` out of
/// `/proc/self/io` content: block-layer bytes plus syscall
/// bytes (the latter include page-cache hits).
fn parse_proc_io(content: &str) -> Option<(u64, u64, u64, u64)> {
    let (mut read_bytes, mut write_bytes) = (None, None);
    let (mut rchar, mut wchar) = (None, None);
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("read_bytes:") {
            read_bytes = rest.trim().parse().ok();
        }
        if let Some(rest) = line.strip_prefix("write_bytes:") {
            write_bytes = rest.trim().parse().ok();
        }
        if let Some(rest) = line.strip_prefix("rchar:") {
            rchar = rest.trim().parse().ok();
        }
        if let Some(rest) = line.strip_prefix("wchar:") {
            wchar = rest.trim().parse().ok();
        }
    }
    Some((read_bytes?, write_bytes?, rchar?, wchar?))
}

/// Parses `(utime_ticks, stime_ticks)` (fields 14 and 15) out
/// of `/proc/self/stat` content. The comm field may contain
/// spaces and parentheses, so fields are split after its last
/// closing parenthesis.
fn parse_proc_stat_cpu_ticks(content: &str) -> Option<(u64, u64)> {
    let after_comm = content.rsplit_once(')')?.1;
    let fields: Vec<&str> = after_comm.split_whitespace().collect();
    // Field 3 (state) is index 0 here; utime is field 14 and
    // stime is field 15, hence indexes 11 and 12.
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    Some((utime, stime))
}

/// Clock ticks per second for `/proc` CPU counters, asked from
/// `getconf CLK_TCK` once per process (falling back to the Linux
/// USER_HZ convention of 100 when `getconf` is unavailable).
fn clock_ticks_per_second() -> u64 {
    static TICKS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *TICKS.get_or_init(|| {
        Command::new("getconf")
            .arg("CLK_TCK")
            .output()
            .ok()
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .and_then(|text| text.trim().parse::<u64>().ok())
            .filter(|ticks| *ticks > 0)
            .unwrap_or(100)
    })
}

/// Total CPU time (user + system, milliseconds) of this process
/// from `/proc/self/stat`; `None` where unavailable.
#[cfg(unix)]
fn cpu_ms_total() -> Option<f64> {
    let content = fs::read_to_string("/proc/self/stat").ok()?;
    let (utime, stime) = parse_proc_stat_cpu_ticks(&content)?;
    Some((utime + stime) as f64 * 1_000.0 / clock_ticks_per_second() as f64)
}

/// Total CPU time of this process; unavailable off Unix.
#[cfg(not(unix))]
fn cpu_ms_total() -> Option<f64> {
    None
}

/// Point-in-time process resource counters used for per-sample
/// deltas.
#[derive(Debug, Clone, Copy)]
struct ResourceSnapshot {
    cpu_ms: f64,
    io_read_bytes: u64,
    io_write_bytes: u64,
    io_rchar_bytes: u64,
    io_wchar_bytes: u64,
}

fn resource_snapshot() -> Option<ResourceSnapshot> {
    let cpu_ms = cpu_ms_total()?;
    let content = fs::read_to_string("/proc/self/io").ok()?;
    let (io_read_bytes, io_write_bytes, io_rchar_bytes, io_wchar_bytes) = parse_proc_io(&content)?;
    Some(ResourceSnapshot {
        cpu_ms,
        io_read_bytes,
        io_write_bytes,
        io_rchar_bytes,
        io_wchar_bytes,
    })
}

fn current_rss_kib() -> Option<u64> {
    let status = fs::read_to_string("/proc/self/status").ok()?;
    parse_vm_rss_kib(&status)
}

/// Resource deltas for one measured span, taken against the
/// snapshot captured before it. Every field stays `None` (the row
/// then reports NOT_RUN) when the OS does not expose it.
#[derive(Debug, Clone, Copy, Default)]
struct SpanResources {
    cpu_ms: Option<f64>,
    rss_kib: Option<u64>,
    io_read_bytes: Option<u64>,
    io_write_bytes: Option<u64>,
    io_rchar_bytes: Option<u64>,
    io_wchar_bytes: Option<u64>,
}

fn span_resources(before: Option<ResourceSnapshot>) -> SpanResources {
    let rss_kib = current_rss_kib();
    let Some(before) = before else {
        return SpanResources {
            cpu_ms: None,
            rss_kib,
            io_read_bytes: None,
            io_write_bytes: None,
            io_rchar_bytes: None,
            io_wchar_bytes: None,
        };
    };
    let Some(after) = resource_snapshot() else {
        return SpanResources {
            cpu_ms: None,
            rss_kib,
            io_read_bytes: None,
            io_write_bytes: None,
            io_rchar_bytes: None,
            io_wchar_bytes: None,
        };
    };
    SpanResources {
        cpu_ms: Some((after.cpu_ms - before.cpu_ms).max(0.0)),
        rss_kib,
        io_read_bytes: Some(after.io_read_bytes.saturating_sub(before.io_read_bytes)),
        io_write_bytes: Some(after.io_write_bytes.saturating_sub(before.io_write_bytes)),
        io_rchar_bytes: Some(after.io_rchar_bytes.saturating_sub(before.io_rchar_bytes)),
        io_wchar_bytes: Some(after.io_wchar_bytes.saturating_sub(before.io_wchar_bytes)),
    }
}

/// splitmix64: tiny deterministic PRNG, no external dependency.
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, upper: u64) -> u64 {
        debug_assert!(upper > 0);
        self.next_u64() % upper
    }
}

struct TaskSpec {
    id: String,
    status: &'static str,
    priority: Option<&'static str>,
    ordinal: i64,
    dependencies: Vec<String>,
}

fn task_id(index: usize) -> String {
    format!("TASK-{}", index + 1)
}

/// Deterministic corpus for `(size, seed)`; see the module docs
/// for the shape. Pure function of its inputs.
fn generate_corpus(size: usize, seed: u64) -> Vec<TaskSpec> {
    let mut rng = SplitMix64::new(seed ^ (size as u64).wrapping_mul(0xD1B5_4A32_D192_ED03));
    let mut ordinals: Vec<i64> = (1..=size as i64).collect();
    let mut index = size;
    while index > 1 {
        index -= 1;
        let swap_with = rng.below(index as u64 + 1) as usize;
        ordinals.swap(index, swap_with);
    }
    let mut specs = Vec::with_capacity(size);
    for i in 0..size {
        let priority = match rng.below(10) {
            0..=2 => Some("high"),
            3..=5 => Some("medium"),
            6..=8 => Some("low"),
            _ => None,
        };
        let status = if rng.below(8) == 0 { "Done" } else { "To Do" };
        let dependencies = if i > 0 && i % 16 == 15 {
            vec![task_id(i - 1)]
        } else {
            Vec::new()
        };
        specs.push(TaskSpec {
            id: task_id(i),
            status,
            priority,
            ordinal: ordinals[i],
            dependencies,
        });
    }
    specs
}

fn io_string(context: &str, error: std::io::Error) -> String {
    format!("{context}: {error}")
}

struct Fixture {
    root: PathBuf,
    project: ProjectContext,
    tasks: Vec<Task>,
    reports: Vec<EligibilityReport>,
    pure_candidates: Vec<NextCandidate>,
    expected_ranked_len: usize,
    top_ranked_ids: Vec<String>,
}

fn write_spec_file(root: &Path, index: usize, spec: &TaskSpec) -> Result<(), String> {
    let priority_line = match spec.priority {
        Some(priority) => format!("priority: {priority}\n"),
        None => String::new(),
    };
    let dep_lines = if spec.dependencies.is_empty() {
        "dependencies: []\n".to_string()
    } else {
        let items: Vec<String> = spec
            .dependencies
            .iter()
            .map(|dep| format!("  - {dep}\n"))
            .collect();
        format!("dependencies:\n{}", items.concat())
    };
    let content = format!(
        "---\nid: {}\ntitle: Corpus task {}\nstatus: {}\n{priority_line}ordinal: {}\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n{dep_lines}---\n\n## Description\n\nSeeded corpus body for {}.\n",
        spec.id, spec.id, spec.status, spec.ordinal, spec.id
    );
    let path = root.join(format!(
        "backlog/tasks/task-{} - Corpus task {}.md",
        index + 1,
        spec.id
    ));
    fs::write(&path, content)
        .map_err(|error| io_string(&format!("write {}", path.display()), error))
}

/// Builds the on-disk fixture for one size and runs the unmeasured
/// canonical-equality checks (plain vs instrumented build, rank
/// and preview) that every measured row later relies on.
fn build_fixture(size: usize, seed: u64) -> Result<Fixture, String> {
    let root = env::temp_dir().join(format!(
        "hodei-boards-hdb111-cost-{seed}-{size}-{}",
        process::id()
    ));
    if root.exists() {
        fs::remove_dir_all(&root)
            .map_err(|error| io_string(&format!("clean {}", root.display()), error))?;
    }
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        let dir_path = root.join(dir);
        fs::create_dir_all(&dir_path)
            .map_err(|error| io_string(&format!("create {}", dir_path.display()), error))?;
    }
    let config_path = root.join("backlog/config.yml");
    fs::write(
        &config_path,
        "\"project_name\": \"Next Cost Corpus\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n",
    )
    .map_err(|error| io_string(&format!("write {}", config_path.display()), error))?;

    let specs = generate_corpus(size, seed);
    for (index, spec) in specs.iter().enumerate() {
        write_spec_file(&root, index, spec)?;
    }
    let project = ProjectContext::open(&root)
        .map_err(|error| format!("open corpus project {}: {error}", root.display()))?;
    let tasks = load_all_tasks(&project)
        .map_err(|error| format!("load corpus {}: {error}", root.display()))?;
    if tasks.len() != size {
        return Err(format!(
            "corpus size {size} loaded {} tasks from {}",
            tasks.len(),
            root.display()
        ));
    }

    // Pure reports (no claim store, no revisions) for the
    // report-crossing phase, produced once as fixture data.
    let reports: Vec<EligibilityReport> = tasks
        .iter()
        .map(|task| {
            explain_eligibility(EligibilityInput {
                task,
                visible_tasks: &tasks,
                config: &project.config,
                claim: ClaimLookup::Known(None),
                provider: PROVIDER_COMPATIBLE_FILE.to_string(),
                claim_scope_visibility: "local".to_string(),
                authorization: AuthorizationVerdict::LocalUnverified,
                requesting_principal: None,
                now_unix: NOW,
                current_revision: None,
                expose_holder: true,
            })
        })
        .collect();

    let plain_candidates = build_next_candidates(&tasks, &reports, &project.config);
    let mut build_instr = NextInstrumentation::default();
    let instrumented_candidates = build_next_candidates_with_instrumentation(
        &tasks,
        &reports,
        &project.config,
        &mut build_instr,
    );
    if instrumented_candidates != plain_candidates {
        return Err(format!(
            "canonical equality failed for build_next_candidates at size {size}"
        ));
    }
    let plain_ranked = rank_next_candidates(plain_candidates.clone());
    let mut rank_instr = NextInstrumentation::default();
    let instrumented_ranked =
        rank_next_candidates_with_instrumentation(plain_candidates.clone(), &mut rank_instr);
    if instrumented_ranked != plain_ranked {
        return Err(format!(
            "canonical equality failed for rank_next_candidates at size {size}"
        ));
    }

    reset_claims(&root)?;
    let plain_preview = preview_next(&project, &tasks, Some("alice"), NOW)
        .map_err(|error| format!("plain preview at size {size}: {error}"))?;
    let mut preview_instr = NextInstrumentation::default();
    let instrumented_preview =
        preview_next_with_instrumentation(&project, &tasks, Some("alice"), NOW, &mut preview_instr)
            .map_err(|error| format!("instrumented preview at size {size}: {error}"))?;
    if instrumented_preview != plain_preview {
        return Err(format!(
            "canonical equality failed for preview_next at size {size}"
        ));
    }
    let top_ranked_ids: Vec<String> = plain_preview
        .ranked_eligible
        .iter()
        .map(|candidate| candidate.task_id.clone())
        .collect();
    if top_ranked_ids.len() < 4 {
        return Err(format!(
            "corpus size {size} seed {seed} yields only {} eligible tasks; contention needs 4",
            top_ranked_ids.len()
        ));
    }

    Ok(Fixture {
        expected_ranked_len: plain_ranked.len(),
        root,
        project,
        tasks,
        reports,
        pure_candidates: plain_candidates,
        top_ranked_ids,
    })
}

/// Fixture garbage collection: deletes every claim record.
/// Always called outside the measured tranche.
fn reset_claims(root: &Path) -> Result<(), String> {
    let locks = root.join("backlog/.locks");
    if locks.exists() {
        fs::remove_dir_all(&locks)
            .map_err(|error| io_string(&format!("reset {}", locks.display()), error))?;
    }
    Ok(())
}

fn preclaim(fixture: &Fixture, task_id: &str, actor: &str) -> Result<(), String> {
    let task = fixture
        .tasks
        .iter()
        .find(|candidate| candidate.id == task_id)
        .ok_or_else(|| format!("corpus task {task_id} missing"))?;
    claim_task(&fixture.project, task, actor, TTL, NOW)
        .map_err(|error| format!("pre-claim {task_id} for {actor}: {error}"))?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scenario {
    Success,
    Contention,
    Resumption,
}

impl Scenario {
    fn phase_name(self) -> &'static str {
        match self {
            Scenario::Success => "claim_next_success",
            Scenario::Contention => "claim_next_contention",
            Scenario::Resumption => "claim_next_resumption",
        }
    }

    fn expected_selected(self, fixture: &Fixture) -> String {
        match self {
            Scenario::Success | Scenario::Resumption => fixture.top_ranked_ids[0].clone(),
            Scenario::Contention => fixture.top_ranked_ids[3].clone(),
        }
    }

    fn expected_recovered(self) -> bool {
        matches!(self, Scenario::Resumption)
    }
}

/// Unmeasured scenario setup: reset the claim store, then install
/// the scenario's pre-reservations.
fn setup_scenario(fixture: &Fixture, scenario: Scenario) -> Result<(), String> {
    reset_claims(&fixture.root)?;
    match scenario {
        Scenario::Success => Ok(()),
        Scenario::Contention => {
            for task_id in &fixture.top_ranked_ids[..3] {
                preclaim(fixture, task_id, "bob")?;
            }
            Ok(())
        }
        Scenario::Resumption => preclaim(fixture, &fixture.top_ranked_ids[0], "alice"),
    }
}

struct Sample {
    external: Duration,
    instr: NextInstrumentation,
    selected: Option<String>,
    resources: SpanResources,
}

impl Sample {
    fn new(instr: NextInstrumentation, selected: Option<String>) -> Self {
        Self {
            external: Duration::ZERO,
            instr,
            selected,
            resources: SpanResources::default(),
        }
    }
}

/// The sixteen counters, extracted for equality across repetitions.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Counts {
    explain_calls: u64,
    claim_reads: u64,
    own_claim_reads: u64,
    task_revision_calls: u64,
    reused_claim_reads: u64,
    reused_task_revision_reads: u64,
    revalidation_claim_reads: u64,
    revalidation_task_revision_reads: u64,
    report_cross_comparisons: u64,
    candidates_built: u64,
    rank_comparisons: u64,
    why_sort_comparisons: u64,
    why_rank_scan_visits: u64,
    authority_lookup_comparisons: u64,
    claim_attempts: u64,
    capsule_deliveries: u64,
}

impl From<&NextInstrumentation> for Counts {
    fn from(instr: &NextInstrumentation) -> Self {
        Self {
            explain_calls: instr.explain_calls,
            claim_reads: instr.claim_reads,
            own_claim_reads: instr.own_claim_reads,
            task_revision_calls: instr.task_revision_calls,
            reused_claim_reads: instr.reused_claim_reads,
            reused_task_revision_reads: instr.reused_task_revision_reads,
            revalidation_claim_reads: instr.revalidation_claim_reads,
            revalidation_task_revision_reads: instr.revalidation_task_revision_reads,
            report_cross_comparisons: instr.report_cross_comparisons,
            candidates_built: instr.candidates_built,
            rank_comparisons: instr.rank_comparisons,
            why_sort_comparisons: instr.why_sort_comparisons,
            why_rank_scan_visits: instr.why_rank_scan_visits,
            authority_lookup_comparisons: instr.authority_lookup_comparisons,
            claim_attempts: instr.claim_attempts,
            capsule_deliveries: instr.capsule_deliveries,
        }
    }
}

impl Counts {
    fn total_comparisons(&self) -> u64 {
        self.report_cross_comparisons
            + self.rank_comparisons
            + self.why_sort_comparisons
            + self.authority_lookup_comparisons
    }

    fn total_reads(&self) -> u64 {
        self.claim_reads
            + self.own_claim_reads
            + self.task_revision_calls
            + self.revalidation_claim_reads
            + self.revalidation_task_revision_reads
    }
}

struct Row {
    size: usize,
    phase: &'static str,
    repetitions: usize,
    selected: Option<String>,
    regime: &'static str,
    processes: usize,
    preparation_p50_ms: f64,
    preparation_p95_ms: f64,
    external_p50_ms: f64,
    external_p95_ms: f64,
    cpu_p50_ms: Option<f64>,
    cpu_p95_ms: Option<f64>,
    rss_p50_kib: Option<f64>,
    rss_p95_kib: Option<f64>,
    io_read_p50_bytes: Option<f64>,
    io_read_p95_bytes: Option<f64>,
    io_write_p50_bytes: Option<f64>,
    io_write_p95_bytes: Option<f64>,
    io_rchar_p50_bytes: Option<f64>,
    io_rchar_p95_bytes: Option<f64>,
    io_wchar_p50_bytes: Option<f64>,
    io_wchar_p95_bytes: Option<f64>,
    resources_status: &'static str,
    counts: Counts,
    phases: Vec<(&'static str, f64, f64)>,
}

/// Linear-interpolation percentile (type 7): rank
/// `p/100 * (n - 1)`, interpolating between the bracketing
/// order statistics.
fn percentile_f64(values: &[f64], percent: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted: Vec<f64> = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    if sorted.len() == 1 {
        return sorted[0];
    }
    let rank = (percent / 100.0) * (sorted.len() - 1) as f64;
    let low = rank.floor() as usize;
    let high = rank.ceil() as usize;
    if low == high {
        return sorted[low];
    }
    let fraction = rank - low as f64;
    sorted[low] + (sorted[high] - sorted[low]) * fraction
}

fn percentile_ms(durations: &[Duration], percent: f64) -> f64 {
    let values: Vec<f64> = durations
        .iter()
        .map(|duration| duration.as_secs_f64() * 1_000.0)
        .collect();
    percentile_f64(&values, percent)
}

/// p50/p95 over values present in every sample; `None` (NOT_RUN)
/// when any sample lacks the field.
trait ResourceValue {
    fn to_f64(self) -> f64;
}

impl ResourceValue for f64 {
    fn to_f64(self) -> f64 {
        self
    }
}

impl ResourceValue for u64 {
    fn to_f64(self) -> f64 {
        self as f64
    }
}

fn resource_p50_p95<T>(values: &[Option<T>]) -> Option<(f64, f64)>
where
    T: ResourceValue + Copy,
{
    let mut present = Vec::with_capacity(values.len());
    for value in values {
        present.push((*value)?.to_f64());
    }
    Some((
        percentile_f64(&present, 50.0),
        percentile_f64(&present, 95.0),
    ))
}

fn p50_p95_ms(durations: &[Duration]) -> (f64, f64) {
    (
        percentile_ms(durations, 50.0),
        percentile_ms(durations, 95.0),
    )
}

fn phase_durations(instr: &NextInstrumentation) -> Vec<(&'static str, Duration)> {
    vec![
        ("claim_read", instr.claim_read_duration),
        ("own_scan", instr.own_scan_duration),
        ("task_revision", instr.task_revision_duration),
        ("eligibility_pure", instr.eligibility_duration),
        ("explain_total", instr.explain_duration),
        ("build_candidates", instr.build_candidates_duration),
        ("rank", instr.rank_duration),
        ("why", instr.why_duration),
        ("collect", instr.collect_duration),
        ("claim_attempt", instr.claim_attempt_duration),
        ("capsule", instr.capsule_duration),
    ]
}

/// Measured samples plus the aligned per-repetition preparation
/// durations (setup time, excluded from every external clock).
struct CollectedSamples {
    samples: Vec<Sample>,
    preparation: Vec<Duration>,
}

/// Runs warmup iterations (discarded), then measured repetitions.
/// `setup` (fixture reset and scenario pre-claims) runs before
/// every iteration outside the timed tranche; only `run` is timed
/// externally. Setup time is itself timed and returned aligned
/// with the measured samples so preparation stays separable from
/// the measured work (HDB-146). Resource snapshots bracket each
/// measured run; the external stamp is taken before the resource
/// reads so sampling never pollutes it.
fn collect_samples<F, G>(
    warmup: usize,
    repetitions: usize,
    mut setup: F,
    mut run: G,
) -> Result<CollectedSamples, String>
where
    F: FnMut() -> Result<(), String>,
    G: FnMut() -> Result<Sample, String>,
{
    for _ in 0..warmup {
        setup()?;
        run()?;
    }
    let mut samples = Vec::with_capacity(repetitions);
    let mut preparation = Vec::with_capacity(repetitions);
    for _ in 0..repetitions {
        let setup_started = Instant::now();
        setup()?;
        preparation.push(setup_started.elapsed());
        let before = resource_snapshot();
        let started = Instant::now();
        let mut sample = run()?;
        sample.external = started.elapsed();
        sample.resources = span_resources(before);
        samples.push(sample);
    }
    Ok(CollectedSamples {
        samples,
        preparation,
    })
}

#[allow(clippy::too_many_arguments)]
fn make_row(
    size: usize,
    phase: &'static str,
    regime: &'static str,
    processes: usize,
    preparation: &[Duration],
    samples: &[Sample],
) -> Result<Row, String> {
    let first = samples
        .first()
        .ok_or_else(|| format!("no samples for phase {phase} at size {size}"))?;
    let expected_counts = Counts::from(&first.instr);
    for (index, sample) in samples.iter().enumerate().skip(1) {
        if Counts::from(&sample.instr) != expected_counts {
            return Err(format!(
                "non-deterministic counts in phase {phase} size {size} at repetition {index}: {:?} != {:?}",
                Counts::from(&sample.instr),
                expected_counts
            ));
        }
        if sample.selected != first.selected {
            return Err(format!(
                "non-deterministic selection in phase {phase} size {size} at repetition {index}"
            ));
        }
    }
    let externals: Vec<Duration> = samples.iter().map(|sample| sample.external).collect();
    let (external_p50_ms, external_p95_ms) = p50_p95_ms(&externals);
    let phase_names: Vec<&'static str> = phase_durations(&first.instr)
        .iter()
        .map(|(name, _)| *name)
        .collect();
    let mut phases = Vec::with_capacity(phase_names.len());
    for (position, name) in phase_names.iter().enumerate() {
        let durations: Vec<Duration> = samples
            .iter()
            .map(|sample| phase_durations(&sample.instr)[position].1)
            .collect();
        let (p50_ms, p95_ms) = p50_p95_ms(&durations);
        phases.push((*name, p50_ms, p95_ms));
    }
    let (preparation_p50_ms, preparation_p95_ms) = p50_p95_ms(preparation);
    let cpu = resource_p50_p95(
        &samples
            .iter()
            .map(|sample| sample.resources.cpu_ms)
            .collect::<Vec<_>>(),
    );
    let rss = resource_p50_p95(
        &samples
            .iter()
            .map(|sample| sample.resources.rss_kib)
            .collect::<Vec<_>>(),
    );
    let io_read = resource_p50_p95(
        &samples
            .iter()
            .map(|sample| sample.resources.io_read_bytes)
            .collect::<Vec<_>>(),
    );
    let io_write = resource_p50_p95(
        &samples
            .iter()
            .map(|sample| sample.resources.io_write_bytes)
            .collect::<Vec<_>>(),
    );
    let io_rchar = resource_p50_p95(
        &samples
            .iter()
            .map(|sample| sample.resources.io_rchar_bytes)
            .collect::<Vec<_>>(),
    );
    let io_wchar = resource_p50_p95(
        &samples
            .iter()
            .map(|sample| sample.resources.io_wchar_bytes)
            .collect::<Vec<_>>(),
    );
    let resources_status = if cpu.is_some()
        && rss.is_some()
        && io_read.is_some()
        && io_write.is_some()
        && io_rchar.is_some()
        && io_wchar.is_some()
    {
        "ok"
    } else {
        RESOURCES_NOT_RUN
    };
    Ok(Row {
        size,
        phase,
        repetitions: samples.len(),
        selected: first.selected.clone(),
        regime,
        processes,
        preparation_p50_ms,
        preparation_p95_ms,
        external_p50_ms,
        external_p95_ms,
        cpu_p50_ms: cpu.map(|(p50, _)| p50),
        cpu_p95_ms: cpu.map(|(_, p95)| p95),
        rss_p50_kib: rss.map(|(p50, _)| p50),
        rss_p95_kib: rss.map(|(_, p95)| p95),
        io_read_p50_bytes: io_read.map(|(p50, _)| p50),
        io_read_p95_bytes: io_read.map(|(_, p95)| p95),
        io_write_p50_bytes: io_write.map(|(p50, _)| p50),
        io_write_p95_bytes: io_write.map(|(_, p95)| p95),
        io_rchar_p50_bytes: io_rchar.map(|(p50, _)| p50),
        io_rchar_p95_bytes: io_rchar.map(|(_, p95)| p95),
        io_wchar_p50_bytes: io_wchar.map(|(p50, _)| p50),
        io_wchar_p95_bytes: io_wchar.map(|(_, p95)| p95),
        resources_status,
        counts: expected_counts,
        phases,
    })
}

fn outcome_selection(outcome: &NextClaimOutcome) -> Option<String> {
    match outcome {
        NextClaimOutcome::Claimed { record, .. } => Some(record.scope.clone()),
        NextClaimOutcome::NoWork { .. } => None,
    }
}

fn outcome_recovered(outcome: &NextClaimOutcome) -> bool {
    matches!(
        outcome,
        NextClaimOutcome::Claimed {
            recovered_existing: true,
            ..
        }
    )
}

fn measure_size(fixture: &Fixture, cli: &Cli) -> Result<Vec<Row>, String> {
    let size = fixture.tasks.len();
    let mut rows = Vec::new();

    // Complete reading command: load the corpus from disk. This
    // is the separated reading observation (HDB-146); the pure
    // phases below reuse the already-loaded fixture tasks.
    {
        let collected = collect_samples(
            cli.warmup,
            cli.repetitions,
            || Ok(()),
            || {
                let tasks = load_all_tasks(&fixture.project)
                    .map_err(|error| format!("load_all_tasks at size {size}: {error}"))?;
                if tasks.len() != size {
                    return Err(format!(
                        "load_all_tasks len {} != {size} at size {size}",
                        tasks.len()
                    ));
                }
                Ok(Sample::new(NextInstrumentation::default(), None))
            },
        )?;
        rows.push(make_row(
            size,
            "load_all_tasks",
            "hot",
            1,
            &collected.preparation,
            &collected.samples,
        )?);
    }

    // Complete why command over the corpus for the baseline top
    // task. `why_task` has no instrumented variant, so this row
    // carries the end-to-end external clock only; its sub-phases
    // (reading, impact, ranking) are the preview_next phases over
    // the same snapshot (HDB-115 shared projection).
    {
        reset_claims(&fixture.root)?;
        let top_id = fixture.top_ranked_ids[0].clone();
        let top_task = fixture
            .tasks
            .iter()
            .find(|task| task.id == top_id)
            .ok_or_else(|| format!("baseline top task {top_id} missing at size {size}"))?;
        let collected = collect_samples(
            cli.warmup,
            cli.repetitions,
            || Ok(()),
            || {
                let report = why_task(
                    &fixture.project,
                    top_task,
                    &fixture.tasks,
                    Some("alice"),
                    NOW,
                )
                .map_err(|error| format!("why_task at size {size}: {error}"))?;
                if report.task_id != top_id
                    || report.selected_next_task_id.as_deref() != Some(top_id.as_str())
                    || !report.eligible
                {
                    return Err(format!(
                        "why_task at size {size} diverged from baseline: task={} selected={:?} eligible={}",
                        report.task_id, report.selected_next_task_id, report.eligible
                    ));
                }
                Ok(Sample::new(
                    NextInstrumentation::default(),
                    report.selected_next_task_id.clone(),
                ))
            },
        )?;
        rows.push(make_row(
            size,
            "why_task",
            "hot",
            1,
            &collected.preparation,
            &collected.samples,
        )?);
    }

    // Pure report crossing over in-memory tasks and reports.
    {
        let collected = collect_samples(
            cli.warmup,
            cli.repetitions,
            || Ok(()),
            || {
                let mut instr = NextInstrumentation::default();
                let candidates = build_next_candidates_with_instrumentation(
                    &fixture.tasks,
                    &fixture.reports,
                    &fixture.project.config,
                    &mut instr,
                );
                if candidates.len() != fixture.pure_candidates.len() {
                    return Err(format!(
                        "build_next_candidates len {} != {} at size {size}",
                        candidates.len(),
                        fixture.pure_candidates.len()
                    ));
                }
                Ok(Sample::new(
                    instr,
                    candidates
                        .first()
                        .map(|candidate| candidate.task_id.clone()),
                ))
            },
        )?;
        rows.push(make_row(
            size,
            "build_next_candidates",
            "hot",
            1,
            &collected.preparation,
            &collected.samples,
        )?);
    }

    // Pure ranking; the candidate clone is fixture preparation in
    // setup, outside the measured tranche.
    {
        let prepared: Rc<RefCell<Option<Vec<NextCandidate>>>> = Rc::new(RefCell::new(None));
        let setup_prepared = Rc::clone(&prepared);
        let pure_candidates = &fixture.pure_candidates;
        let collected = collect_samples(
            cli.warmup,
            cli.repetitions,
            move || {
                *setup_prepared.borrow_mut() = Some(pure_candidates.clone());
                Ok(())
            },
            {
                let prepared_run = Rc::clone(&prepared);
                move || {
                    let candidates = prepared_run
                        .borrow_mut()
                        .take()
                        .ok_or_else(|| "prepared candidates missing".to_string())?;
                    let mut instr = NextInstrumentation::default();
                    let ranked = rank_next_candidates_with_instrumentation(candidates, &mut instr);
                    if ranked.len() != fixture.expected_ranked_len {
                        return Err(format!(
                            "rank_next_candidates len {} != {} at size {size}",
                            ranked.len(),
                            fixture.expected_ranked_len
                        ));
                    }
                    Ok(Sample::new(
                        instr,
                        ranked.first().map(|candidate| candidate.task_id.clone()),
                    ))
                }
            },
        )?;
        rows.push(make_row(
            size,
            "rank_next_candidates",
            "hot",
            1,
            &collected.preparation,
            &collected.samples,
        )?);
    }

    // Collection and preview against the live claim store.
    {
        reset_claims(&fixture.root)?;
        let collected = collect_samples(
            cli.warmup,
            cli.repetitions,
            || Ok(()),
            || {
                let mut instr = NextInstrumentation::default();
                let selection = preview_next_with_instrumentation(
                    &fixture.project,
                    &fixture.tasks,
                    Some("alice"),
                    NOW,
                    &mut instr,
                )
                .map_err(|error| format!("preview_next at size {size}: {error}"))?;
                Ok(Sample::new(
                    instr,
                    selection
                        .selected
                        .as_ref()
                        .map(|candidate| candidate.task_id.clone()),
                ))
            },
        )?;
        rows.push(make_row(
            size,
            "preview_next",
            "hot",
            1,
            &collected.preparation,
            &collected.samples,
        )?);
    }

    // claim_next scenarios, each validated once against its plain
    // counterpart before the measured repetitions.
    for scenario in [
        Scenario::Success,
        Scenario::Contention,
        Scenario::Resumption,
    ] {
        setup_scenario(fixture, scenario)?;
        let plain = claim_next(
            &fixture.project,
            &fixture.tasks,
            "alice",
            TTL,
            NOW,
            DEFAULT_BUDGET_BYTES,
        )
        .map_err(|error| format!("plain claim_next {:?} at size {size}: {error}", scenario))?;
        let expected = scenario.expected_selected(fixture);
        if outcome_selection(&plain).as_deref() != Some(expected.as_str())
            || outcome_recovered(&plain) != scenario.expected_recovered()
        {
            return Err(format!(
                "plain claim_next {:?} at size {size} selected {:?} recovered={} expected {:?} recovered={}",
                scenario,
                outcome_selection(&plain),
                outcome_recovered(&plain),
                expected,
                scenario.expected_recovered()
            ));
        }
        let collected = collect_samples(
            cli.warmup,
            cli.repetitions,
            move || setup_scenario(fixture, scenario),
            move || {
                let mut instr = NextInstrumentation::default();
                let outcome = claim_next_with_instrumentation(
                    &fixture.project,
                    &fixture.tasks,
                    "alice",
                    TTL,
                    NOW,
                    DEFAULT_BUDGET_BYTES,
                    &mut instr,
                )
                .map_err(|error| format!("claim_next {:?} at size {size}: {error}", scenario))?;
                if outcome_selection(&outcome).as_deref() != Some(expected.as_str())
                    || outcome_recovered(&outcome) != scenario.expected_recovered()
                {
                    return Err(format!(
                        "instrumented claim_next {:?} at size {size} diverged from plain selection",
                        scenario
                    ));
                }
                Ok(Sample::new(instr, outcome_selection(&outcome)))
            },
        )?;
        rows.push(make_row(
            size,
            scenario.phase_name(),
            "hot",
            1,
            &collected.preparation,
            &collected.samples,
        )?);
    }

    Ok(rows)
}

/// Arguments of one `--worker-claim` subprocess (internal mode,
/// spawned by the parent race tranche; not a public facade).
struct WorkerArgs {
    root: PathBuf,
    actor: String,
    ready: PathBuf,
    go: PathBuf,
    top: String,
}

fn parse_worker_args(args: &[String]) -> Result<WorkerArgs, String> {
    let mut root = None;
    let mut actor = None;
    let mut ready = None;
    let mut go = None;
    let mut top = None;
    let mut index = 0;
    while index < args.len() {
        let flag = args[index].clone();
        let take = |index: &mut usize| -> Result<String, String> {
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or_else(|| format!("worker flag {flag} expects a value"))
        };
        match flag.as_str() {
            "--worker-claim" => {}
            "--root" => root = Some(PathBuf::from(take(&mut index)?)),
            "--actor" => actor = Some(take(&mut index)?),
            "--ready" => ready = Some(PathBuf::from(take(&mut index)?)),
            "--go" => go = Some(PathBuf::from(take(&mut index)?)),
            "--top" => top = Some(take(&mut index)?),
            other => return Err(format!("worker: unknown argument '{other}'")),
        }
        index += 1;
    }
    Ok(WorkerArgs {
        root: root.ok_or_else(|| "worker: --root missing".to_string())?,
        actor: actor.ok_or_else(|| "worker: --actor missing".to_string())?,
        ready: ready.ok_or_else(|| "worker: --ready missing".to_string())?,
        go: go.ok_or_else(|| "worker: --go missing".to_string())?,
        top: top.ok_or_else(|| "worker: --top missing".to_string())?,
    })
}

fn span_json(external: Duration, resources: SpanResources) -> serde_json::Value {
    serde_json::json!({
        "external_ms": external.as_secs_f64() * 1_000.0,
        "cpu_ms": resources.cpu_ms,
        "rss_kib": resources.rss_kib,
        "io_read_bytes": resources.io_read_bytes,
        "io_write_bytes": resources.io_write_bytes,
        "io_rchar_bytes": resources.io_rchar_bytes,
        "io_wchar_bytes": resources.io_wchar_bytes,
    })
}

fn counts_json(counts: &Counts) -> serde_json::Value {
    serde_json::json!({
        "explain_calls": counts.explain_calls,
        "claim_reads": counts.claim_reads,
        "own_claim_reads": counts.own_claim_reads,
        "task_revision_calls": counts.task_revision_calls,
        "reused_claim_reads": counts.reused_claim_reads,
        "reused_task_revision_reads": counts.reused_task_revision_reads,
        "revalidation_claim_reads": counts.revalidation_claim_reads,
        "revalidation_task_revision_reads": counts.revalidation_task_revision_reads,
        "report_cross_comparisons": counts.report_cross_comparisons,
        "candidates_built": counts.candidates_built,
        "rank_comparisons": counts.rank_comparisons,
        "why_sort_comparisons": counts.why_sort_comparisons,
        "why_rank_scan_visits": counts.why_rank_scan_visits,
        "authority_lookup_comparisons": counts.authority_lookup_comparisons,
        "claim_attempts": counts.claim_attempts,
        "capsule_deliveries": counts.capsule_deliveries,
    })
}

fn instr_json(instr: &NextInstrumentation) -> serde_json::Value {
    let phases: serde_json::Map<String, serde_json::Value> = phase_durations(instr)
        .iter()
        .map(|(name, duration)| {
            (
                (*name).to_string(),
                serde_json::json!(duration.as_secs_f64() * 1_000.0),
            )
        })
        .collect();
    serde_json::json!({
        "counts": counts_json(&Counts::from(instr)),
        "phases_ms": phases,
    })
}

/// One race worker: load, why and preview against the shared
/// fixture, signal ready, wait at the barrier for the go file,
/// then claim exactly once for its own actor. Emits one JSON
/// object on stdout; the parent pools these spans as the
/// `cold_process` tranche.
fn run_worker(args: &[String]) -> Result<(), String> {
    let process_started = Instant::now();
    let worker = parse_worker_args(args)?;
    let project = ProjectContext::open(&worker.root).map_err(|error| {
        format!(
            "worker {} open {}: {error}",
            worker.actor,
            worker.root.display()
        )
    })?;

    let load_started = Instant::now();
    let startup_ms = load_started.duration_since(process_started).as_secs_f64() * 1_000.0;
    let before = resource_snapshot();
    let started = Instant::now();
    let tasks = load_all_tasks(&project).map_err(|error| format!("worker load: {error}"))?;
    let load_external = started.elapsed();
    let load_resources = span_resources(before);

    let top_task = tasks
        .iter()
        .find(|task| task.id == worker.top)
        .ok_or_else(|| format!("worker: baseline top task {} missing", worker.top))?;

    let before = resource_snapshot();
    let started = Instant::now();
    let report = why_task(&project, top_task, &tasks, Some(&worker.actor), NOW)
        .map_err(|error| format!("worker why: {error}"))?;
    let why_external = started.elapsed();
    let why_resources = span_resources(before);
    if report.selected_next_task_id.as_deref() != Some(worker.top.as_str()) {
        return Err(format!(
            "worker why selected {:?} != baseline top {}",
            report.selected_next_task_id, worker.top
        ));
    }

    let before = resource_snapshot();
    let started = Instant::now();
    let mut preview_instr = NextInstrumentation::default();
    let selection = preview_next_with_instrumentation(
        &project,
        &tasks,
        Some(&worker.actor),
        NOW,
        &mut preview_instr,
    )
    .map_err(|error| format!("worker preview: {error}"))?;
    let preview_external = started.elapsed();
    let preview_resources = span_resources(before);
    let preview_selected = selection
        .selected
        .as_ref()
        .map(|candidate| candidate.task_id.clone());
    if preview_selected.as_deref() != Some(worker.top.as_str()) {
        return Err(format!(
            "worker preview selected {preview_selected:?} != baseline top {}",
            worker.top
        ));
    }

    fs::write(&worker.ready, &worker.actor)
        .map_err(|error| io_string(&format!("worker ready {}", worker.ready.display()), error))?;
    let barrier_started = Instant::now();
    while !worker.go.exists() {
        if barrier_started.elapsed() > BARRIER_TIMEOUT {
            return Err(format!(
                "worker {} timed out waiting for the go signal",
                worker.actor
            ));
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    let before = resource_snapshot();
    let started = Instant::now();
    let mut claim_instr = NextInstrumentation::default();
    let outcome = claim_next_with_instrumentation(
        &project,
        &tasks,
        &worker.actor,
        TTL,
        NOW,
        DEFAULT_BUDGET_BYTES,
        &mut claim_instr,
    )
    .map_err(|error| format!("worker claim: {error}"))?;
    let claim_external = started.elapsed();
    let claim_resources = span_resources(before);
    let (selected, recovered, skipped) = match &outcome {
        NextClaimOutcome::Claimed {
            recovered_existing,
            skipped,
            ..
        } => (
            outcome_selection(&outcome),
            *recovered_existing,
            skipped.len(),
        ),
        NextClaimOutcome::NoWork { skipped, .. } => (None, false, skipped.len()),
    };

    let mut document = serde_json::json!({
        "actor": worker.actor,
        "startup_ms": startup_ms,
        "load": span_json(load_external, load_resources),
        "why": span_json(why_external, why_resources),
        "preview": span_json(preview_external, preview_resources),
        "claim": span_json(claim_external, claim_resources),
    });
    document["why"]["selected"] = serde_json::json!(report.selected_next_task_id);
    document["preview"]["selected"] = serde_json::json!(preview_selected);
    document["preview"]["instr"] = instr_json(&preview_instr);
    document["claim"]["selected"] = serde_json::json!(selected);
    document["claim"]["recovered"] = serde_json::json!(recovered);
    document["claim"]["skipped"] = serde_json::json!(skipped);
    document["claim"]["instr"] = instr_json(&claim_instr);
    println!("{document}");
    std::io::stdout().flush().ok();
    Ok(())
}

/// Per-size summary of the multi-agent race tranche: pooled
/// per-agent claim spans and wave wall clocks, plus the
/// exclusivity verdict the parent enforced per wave.
struct RaceSummary {
    size: usize,
    processes: usize,
    waves: usize,
    wave_wall_p50_ms: f64,
    wave_wall_p95_ms: f64,
    claim_p50_ms: f64,
    claim_p95_ms: f64,
    claim_cpu_p50_ms: Option<f64>,
    claim_cpu_p95_ms: Option<f64>,
    claim_rss_p50_kib: Option<f64>,
    claim_rss_p95_kib: Option<f64>,
    claim_io_read_p50_bytes: Option<f64>,
    claim_io_read_p95_bytes: Option<f64>,
    claim_io_write_p50_bytes: Option<f64>,
    claim_io_write_p95_bytes: Option<f64>,
    claim_io_rchar_p50_bytes: Option<f64>,
    claim_io_rchar_p95_bytes: Option<f64>,
    claim_io_wchar_p50_bytes: Option<f64>,
    claim_io_wchar_p95_bytes: Option<f64>,
    resources_status: &'static str,
    claimed_per_wave: Vec<usize>,
    skipped_total: usize,
}

fn ms_duration(ms: f64) -> Duration {
    Duration::from_secs_f64(ms.max(0.0) / 1_000.0)
}

fn json_f64(value: &serde_json::Value, key: &str) -> Result<f64, String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_f64)
        .ok_or_else(|| format!("worker output missing numeric '{key}'"))
}

fn json_opt_f64(value: &serde_json::Value, key: &str) -> Option<f64> {
    value.get(key).and_then(serde_json::Value::as_f64)
}

fn json_opt_u64(value: &serde_json::Value, key: &str) -> Option<u64> {
    value.get(key).and_then(serde_json::Value::as_u64)
}

fn json_string(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
}

fn parse_span(value: &serde_json::Value) -> Result<(Duration, SpanResources), String> {
    Ok((
        ms_duration(json_f64(value, "external_ms")?),
        SpanResources {
            cpu_ms: json_opt_f64(value, "cpu_ms"),
            rss_kib: json_opt_u64(value, "rss_kib"),
            io_read_bytes: json_opt_u64(value, "io_read_bytes"),
            io_write_bytes: json_opt_u64(value, "io_write_bytes"),
            io_rchar_bytes: json_opt_u64(value, "io_rchar_bytes"),
            io_wchar_bytes: json_opt_u64(value, "io_wchar_bytes"),
        },
    ))
}

fn instr_from_json(value: &serde_json::Value) -> Result<NextInstrumentation, String> {
    let counts = value
        .get("counts")
        .ok_or_else(|| "worker instr missing counts".to_string())?;
    let req = |key: &str| -> Result<u64, String> {
        counts
            .get(key)
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| format!("worker instr counts missing '{key}'"))
    };
    let phases = value
        .get("phases_ms")
        .ok_or_else(|| "worker instr missing phases_ms".to_string())?;
    let phase_ms =
        |name: &str| -> Result<Duration, String> { Ok(ms_duration(json_f64(phases, name)?)) };
    Ok(NextInstrumentation {
        explain_calls: req("explain_calls")?,
        claim_reads: req("claim_reads")?,
        own_claim_reads: req("own_claim_reads")?,
        task_revision_calls: req("task_revision_calls")?,
        reused_claim_reads: req("reused_claim_reads")?,
        reused_task_revision_reads: req("reused_task_revision_reads")?,
        revalidation_claim_reads: req("revalidation_claim_reads")?,
        revalidation_task_revision_reads: req("revalidation_task_revision_reads")?,
        report_cross_comparisons: req("report_cross_comparisons")?,
        candidates_built: req("candidates_built")?,
        rank_comparisons: req("rank_comparisons")?,
        why_sort_comparisons: req("why_sort_comparisons")?,
        why_rank_scan_visits: req("why_rank_scan_visits")?,
        authority_lookup_comparisons: req("authority_lookup_comparisons")?,
        claim_attempts: req("claim_attempts")?,
        capsule_deliveries: req("capsule_deliveries")?,
        claim_read_duration: phase_ms("claim_read")?,
        own_scan_duration: phase_ms("own_scan")?,
        task_revision_duration: phase_ms("task_revision")?,
        eligibility_duration: phase_ms("eligibility_pure")?,
        explain_duration: phase_ms("explain_total")?,
        build_candidates_duration: phase_ms("build_candidates")?,
        rank_duration: phase_ms("rank")?,
        why_duration: phase_ms("why")?,
        collect_duration: phase_ms("collect")?,
        claim_attempt_duration: phase_ms("claim_attempt")?,
        capsule_duration: phase_ms("capsule")?,
    })
}

/// Races `--processes` fresh worker agents per wave against the
/// shared fixture store and pools their pre-barrier spans as
/// `cold_process` rows. Exclusivity and baseline membership are
/// enforced here: a duplicated or out-of-baseline selection, a
/// recovered reservation for a fresh actor, or an unexplained
/// no-work fails the whole run.
fn run_race_tranche(fixture: &Fixture, cli: &Cli) -> Result<(Vec<Row>, RaceSummary), String> {
    let size = fixture.tasks.len();
    let processes = cli.processes;
    let top = fixture.top_ranked_ids[0].clone();
    let baseline: HashSet<&str> = fixture.top_ranked_ids.iter().map(String::as_str).collect();
    let executable =
        env::current_exe().map_err(|error| format!("locate worker executable: {error}"))?;

    let mut load_samples: Vec<Sample> = Vec::new();
    let mut load_preparation: Vec<Duration> = Vec::new();
    let mut why_samples: Vec<Sample> = Vec::new();
    let mut why_preparation: Vec<Duration> = Vec::new();
    let mut preview_samples: Vec<Sample> = Vec::new();
    let mut preview_preparation: Vec<Duration> = Vec::new();
    let mut wave_walls: Vec<Duration> = Vec::new();
    let mut claim_externals: Vec<Duration> = Vec::new();
    let mut claim_resources: Vec<SpanResources> = Vec::new();
    let mut claimed_per_wave: Vec<usize> = Vec::new();
    let mut skipped_total: usize = 0;

    for wave in 0..cli.repetitions {
        reset_claims(&fixture.root)?;
        let barrier_dir = fixture.root.join(format!(
            "backlog/.hdb146-race-{}-{size}-{wave}",
            process::id()
        ));
        if barrier_dir.exists() {
            fs::remove_dir_all(&barrier_dir)
                .map_err(|error| io_string(&format!("reset {}", barrier_dir.display()), error))?;
        }
        fs::create_dir_all(&barrier_dir)
            .map_err(|error| io_string(&format!("create {}", barrier_dir.display()), error))?;
        let go = barrier_dir.join("go");
        let mut children = Vec::with_capacity(processes);
        let mut ready_paths = Vec::with_capacity(processes);
        for index in 0..processes {
            let actor = format!("agent-{index}");
            let ready = barrier_dir.join(format!("ready-{index}"));
            let child = Command::new(&executable)
                .arg("--worker-claim")
                .arg("--root")
                .arg(&fixture.root)
                .arg("--actor")
                .arg(&actor)
                .arg("--ready")
                .arg(&ready)
                .arg("--go")
                .arg(&go)
                .arg("--top")
                .arg(&top)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|error| format!("spawn worker {actor}: {error}"))?;
            children.push(child);
            ready_paths.push(ready);
        }

        let barrier_started = Instant::now();
        loop {
            let ready_count = ready_paths.iter().filter(|path| path.exists()).count();
            if ready_count == processes {
                break;
            }
            if barrier_started.elapsed() > BARRIER_TIMEOUT {
                for child in &mut children {
                    let _ = child.kill();
                }
                return Err(format!(
                    "race wave {wave} at size {size}: only {ready_count}/{processes} workers reached the barrier"
                ));
            }
            let mut exited_early: Option<(usize, std::process::ExitStatus)> = None;
            for (index, child) in children.iter_mut().enumerate() {
                match child.try_wait() {
                    Ok(Some(status)) => {
                        exited_early = Some((index, status));
                        break;
                    }
                    Ok(None) => {}
                    Err(error) => return Err(format!("race wave {wave}: poll worker: {error}")),
                }
            }
            if let Some((index, status)) = exited_early {
                let output = children
                    .swap_remove(index)
                    .wait_with_output()
                    .map_err(|error| format!("race wave {wave}: collect failed worker: {error}"))?;
                return Err(format!(
                    "race wave {wave} at size {size}: worker {index} exited {status} before the barrier: {}",
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        let wave_started = Instant::now();
        fs::write(&go, "go")
            .map_err(|error| io_string(&format!("race go {}", go.display()), error))?;
        let mut claimed: HashSet<String> = HashSet::new();
        for (index, child) in children.into_iter().enumerate() {
            let output = child
                .wait_with_output()
                .map_err(|error| format!("race wave {wave}: join worker {index}: {error}"))?;
            if !output.status.success() {
                return Err(format!(
                    "race wave {wave} at size {size}: worker {index} failed {}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                ));
            }
            let text = String::from_utf8(output.stdout)
                .map_err(|error| format!("race wave {wave}: worker output not UTF-8: {error}"))?;
            let document: serde_json::Value = serde_json::from_str(text.trim())
                .map_err(|error| format!("race wave {wave}: parse worker output: {error}"))?;
            let actor = json_string(&document, "actor")
                .ok_or_else(|| format!("race wave {wave}: worker output missing actor"))?;
            if actor != format!("agent-{index}") {
                return Err(format!(
                    "race wave {wave}: worker {index} reported actor {actor}"
                ));
            }
            let startup_ms = json_f64(&document, "startup_ms")?;

            let (load_external, load_resources) = parse_span(
                document
                    .get("load")
                    .ok_or_else(|| "worker output missing load span".to_string())?,
            )?;
            load_preparation.push(ms_duration(startup_ms));
            load_samples.push(Sample {
                external: load_external,
                instr: NextInstrumentation::default(),
                selected: None,
                resources: load_resources,
            });

            let why_value = document
                .get("why")
                .ok_or_else(|| "worker output missing why span".to_string())?;
            let (why_external, why_resources) = parse_span(why_value)?;
            why_preparation.push(load_external);
            why_samples.push(Sample {
                external: why_external,
                instr: NextInstrumentation::default(),
                selected: json_string(why_value, "selected"),
                resources: why_resources,
            });

            let preview_value = document
                .get("preview")
                .ok_or_else(|| "worker output missing preview span".to_string())?;
            let (preview_external, preview_resources) = parse_span(preview_value)?;
            preview_preparation.push(load_external + why_external);
            preview_samples.push(Sample {
                external: preview_external,
                instr: instr_from_json(
                    preview_value
                        .get("instr")
                        .ok_or_else(|| "worker preview missing instr".to_string())?,
                )?,
                selected: json_string(preview_value, "selected"),
                resources: preview_resources,
            });

            let claim_value = document
                .get("claim")
                .ok_or_else(|| "worker output missing claim span".to_string())?;
            let (claim_external, claim_res) = parse_span(claim_value)?;
            claim_externals.push(claim_external);
            claim_resources.push(claim_res);
            skipped_total += claim_value
                .get("skipped")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0) as usize;
            if claim_value
                .get("recovered")
                .and_then(serde_json::Value::as_bool)
                == Some(true)
            {
                return Err(format!(
                    "race wave {wave} at size {size}: fresh actor {actor} recovered an existing reservation"
                ));
            }
            if let Some(selected_task) = json_string(claim_value, "selected") {
                if !baseline.contains(selected_task.as_str()) {
                    return Err(format!(
                        "race wave {wave} at size {size}: actor {actor} claimed {selected_task} outside the baseline ranked-eligible set"
                    ));
                }
                if !claimed.insert(selected_task.clone()) {
                    return Err(format!(
                        "race wave {wave} at size {size}: exclusivity violated, {selected_task} claimed twice"
                    ));
                }
            }
        }
        wave_walls.push(wave_started.elapsed());
        let claimed_count = claimed.len();
        if claimed_count < processes && claimed_count != baseline.len() {
            return Err(format!(
                "race wave {wave} at size {size}: {claimed_count}/{processes} agents claimed but the baseline pool has {} eligible tasks",
                baseline.len()
            ));
        }
        claimed_per_wave.push(claimed_count);
        if let Err(error) = fs::remove_dir_all(&barrier_dir) {
            eprintln!("warning: cleanup {} failed: {error}", barrier_dir.display());
        }
    }

    let rows = vec![
        make_row(
            size,
            "load_all_tasks",
            "cold_process",
            processes,
            &load_preparation,
            &load_samples,
        )?,
        make_row(
            size,
            "why_task",
            "cold_process",
            processes,
            &why_preparation,
            &why_samples,
        )?,
        make_row(
            size,
            "preview_next",
            "cold_process",
            processes,
            &preview_preparation,
            &preview_samples,
        )?,
    ];
    let (wave_wall_p50_ms, wave_wall_p95_ms) = p50_p95_ms(&wave_walls);
    let (claim_p50_ms, claim_p95_ms) = p50_p95_ms(&claim_externals);
    let cpu = resource_p50_p95(
        &claim_resources
            .iter()
            .map(|res| res.cpu_ms)
            .collect::<Vec<_>>(),
    );
    let rss = resource_p50_p95(
        &claim_resources
            .iter()
            .map(|res| res.rss_kib)
            .collect::<Vec<_>>(),
    );
    let io_read = resource_p50_p95(
        &claim_resources
            .iter()
            .map(|res| res.io_read_bytes)
            .collect::<Vec<_>>(),
    );
    let io_write = resource_p50_p95(
        &claim_resources
            .iter()
            .map(|res| res.io_write_bytes)
            .collect::<Vec<_>>(),
    );
    let io_rchar = resource_p50_p95(
        &claim_resources
            .iter()
            .map(|res| res.io_rchar_bytes)
            .collect::<Vec<_>>(),
    );
    let io_wchar = resource_p50_p95(
        &claim_resources
            .iter()
            .map(|res| res.io_wchar_bytes)
            .collect::<Vec<_>>(),
    );
    let resources_status = if cpu.is_some()
        && rss.is_some()
        && io_read.is_some()
        && io_write.is_some()
        && io_rchar.is_some()
        && io_wchar.is_some()
    {
        "ok"
    } else {
        RESOURCES_NOT_RUN
    };
    Ok((
        rows,
        RaceSummary {
            size,
            processes,
            waves: cli.repetitions,
            wave_wall_p50_ms,
            wave_wall_p95_ms,
            claim_p50_ms,
            claim_p95_ms,
            claim_cpu_p50_ms: cpu.map(|(p50, _)| p50),
            claim_cpu_p95_ms: cpu.map(|(_, p95)| p95),
            claim_rss_p50_kib: rss.map(|(p50, _)| p50),
            claim_rss_p95_kib: rss.map(|(_, p95)| p95),
            claim_io_read_p50_bytes: io_read.map(|(p50, _)| p50),
            claim_io_read_p95_bytes: io_read.map(|(_, p95)| p95),
            claim_io_write_p50_bytes: io_write.map(|(p50, _)| p50),
            claim_io_write_p95_bytes: io_write.map(|(_, p95)| p95),
            claim_io_rchar_p50_bytes: io_rchar.map(|(p50, _)| p50),
            claim_io_rchar_p95_bytes: io_rchar.map(|(_, p95)| p95),
            claim_io_wchar_p50_bytes: io_wchar.map(|(p50, _)| p50),
            claim_io_wchar_p95_bytes: io_wchar.map(|(_, p95)| p95),
            resources_status,
            claimed_per_wave,
            skipped_total,
        },
    ))
}

fn header_lines(cli: &Cli, args: &[String], fixture_build_ms: &[(usize, f64)]) -> Vec<String> {
    let mut lines = vec![
        "# next-claim-cost baseline (HDB-111)".to_string(),
        format!("revision: {GIT_REVISION}"),
        format!("profile: {BUILD_PROFILE}"),
        format!("seed: {}", cli.seed),
        format!(
            "sizes: {}",
            cli.sizes
                .iter()
                .map(|size| size.to_string())
                .collect::<Vec<_>>()
                .join(",")
        ),
        format!("repetitions: {}", cli.repetitions),
        format!("warmup: {}", cli.warmup),
        format!("processes: {}", cli.processes),
        "regimes: hot=in-process after warmup; cold_process=fresh worker first-touch (no warmup); preparation=timed setup excluded from external clocks".to_string(),
        "cold_notice: page-cache cold NOT_RUN (cache purge requires privileges); cold_process is process-cold only".to_string(),
        "resources: cpu=/proc/self/stat utime+stime delta ms; rss=/proc/self/status VmRSS KiB at sample end; io=/proc/self/io read_bytes/write_bytes + rchar/wchar deltas; cpu quantum=1/CLK_TCK (10ms at 100Hz, shorter spans read 0); NOT_RUN=null".to_string(),
        "race: waves=repetitions; exclusivity and baseline membership enforced by the parent".to_string(),
        "percentile: linear-interpolation (type 7)".to_string(),
        format!("corpus: {CORPUS_DESCRIPTION}"),
        format!("args: {}", args.join(" ")),
        "fixture_gc: outside measured tranche".to_string(),
        "compilation: separate (build the example before running it)".to_string(),
    ];
    for (size, ms) in fixture_build_ms {
        lines.push(format!(
            "fixture_build_ms: size={size} ms={ms:.3} (preparation, excluded)"
        ));
    }
    lines
}

fn fmt_opt_ms(value: Option<f64>) -> String {
    value.map_or_else(|| "NOT_RUN".to_string(), |ms| format!("{ms:.3}"))
}

fn fmt_opt_count(value: Option<f64>) -> String {
    value.map_or_else(|| "NOT_RUN".to_string(), |count| format!("{count:.0}"))
}

fn render_text(
    cli: &Cli,
    args: &[String],
    rows: &[Row],
    races: &[RaceSummary],
    fixture_build_ms: &[(usize, f64)],
) -> String {
    let mut out = String::new();
    for line in header_lines(cli, args, fixture_build_ms) {
        out.push_str(&line);
        out.push('\n');
    }
    for row in rows {
        let counts = &row.counts;
        out.push_str(&format!(
            "\nsize={} phase={} repetitions={} selected={} regime={} processes={} preparation_p50_ms={:.3} preparation_p95_ms={:.3}\n  external_p50_ms={:.3} external_p95_ms={:.3}\n  resources_p50: cpu_ms={} rss_kib={} io_read_bytes={} io_write_bytes={} io_rchar_bytes={} io_wchar_bytes={} resources_status={}\n  resources_p95: cpu_ms={} rss_kib={} io_read_bytes={} io_write_bytes={} io_rchar_bytes={} io_wchar_bytes={}\n  comparisons={} reads={} explain_calls={} claim_reads={} own_claim_reads={} task_revision_calls={} reused_claim_reads={} reused_task_revision_reads={} revalidation_claim_reads={} revalidation_task_revision_reads={}\n  report_cross_comparisons={} candidates_built={} rank_comparisons={} why_sort_comparisons={} why_rank_scan_visits={} authority_lookup_comparisons={}\n  claim_attempts={} capsule_deliveries={}\n",
            row.size,
            row.phase,
            row.repetitions,
            row.selected.as_deref().unwrap_or("-"),
            row.regime,
            row.processes,
            row.preparation_p50_ms,
            row.preparation_p95_ms,
            row.external_p50_ms,
            row.external_p95_ms,
            fmt_opt_ms(row.cpu_p50_ms),
            fmt_opt_count(row.rss_p50_kib),
            fmt_opt_count(row.io_read_p50_bytes),
            fmt_opt_count(row.io_write_p50_bytes),
            fmt_opt_count(row.io_rchar_p50_bytes),
            fmt_opt_count(row.io_wchar_p50_bytes),
            row.resources_status,
            fmt_opt_ms(row.cpu_p95_ms),
            fmt_opt_count(row.rss_p95_kib),
            fmt_opt_count(row.io_read_p95_bytes),
            fmt_opt_count(row.io_write_p95_bytes),
            fmt_opt_count(row.io_rchar_p95_bytes),
            fmt_opt_count(row.io_wchar_p95_bytes),
            counts.total_comparisons(),
            counts.total_reads(),
            counts.explain_calls,
            counts.claim_reads,
            counts.own_claim_reads,
            counts.task_revision_calls,
            counts.reused_claim_reads,
            counts.reused_task_revision_reads,
            counts.revalidation_claim_reads,
            counts.revalidation_task_revision_reads,
            counts.report_cross_comparisons,
            counts.candidates_built,
            counts.rank_comparisons,
            counts.why_sort_comparisons,
            counts.why_rank_scan_visits,
            counts.authority_lookup_comparisons,
            counts.claim_attempts,
            counts.capsule_deliveries,
        ));
        let p50: Vec<String> = row
            .phases
            .iter()
            .map(|(name, p50, _)| format!("{name}={p50:.3}"))
            .collect();
        let p95: Vec<String> = row
            .phases
            .iter()
            .map(|(name, _, p95)| format!("{name}={p95:.3}"))
            .collect();
        out.push_str(&format!("  phase_p50_ms: {}\n", p50.join(" ")));
        out.push_str(&format!("  phase_p95_ms: {}\n", p95.join(" ")));
    }
    for race in races {
        let claimed: Vec<String> = race.claimed_per_wave.iter().map(usize::to_string).collect();
        out.push_str(&format!(
            "\nrace size={} processes={} waves={} exclusivity=ok claimed_per_wave={} skipped_total={}\n  wave_wall_p50_ms={:.3} wave_wall_p95_ms={:.3} claim_p50_ms={:.3} claim_p95_ms={:.3}\n  claim_resources_p50: cpu_ms={} rss_kib={} io_read_bytes={} io_write_bytes={} io_rchar_bytes={} io_wchar_bytes={} resources_status={}\n  claim_resources_p95: cpu_ms={} rss_kib={} io_read_bytes={} io_write_bytes={} io_rchar_bytes={} io_wchar_bytes={}\n",
            race.size,
            race.processes,
            race.waves,
            claimed.join(","),
            race.skipped_total,
            race.wave_wall_p50_ms,
            race.wave_wall_p95_ms,
            race.claim_p50_ms,
            race.claim_p95_ms,
            fmt_opt_ms(race.claim_cpu_p50_ms),
            fmt_opt_count(race.claim_rss_p50_kib),
            fmt_opt_count(race.claim_io_read_p50_bytes),
            fmt_opt_count(race.claim_io_write_p50_bytes),
            fmt_opt_count(race.claim_io_rchar_p50_bytes),
            fmt_opt_count(race.claim_io_wchar_p50_bytes),
            race.resources_status,
            fmt_opt_ms(race.claim_cpu_p95_ms),
            fmt_opt_count(race.claim_rss_p95_kib),
            fmt_opt_count(race.claim_io_read_p95_bytes),
            fmt_opt_count(race.claim_io_write_p95_bytes),
            fmt_opt_count(race.claim_io_rchar_p95_bytes),
            fmt_opt_count(race.claim_io_wchar_p95_bytes),
        ));
    }
    out
}

fn render_json(
    cli: &Cli,
    args: &[String],
    rows: &[Row],
    races: &[RaceSummary],
    fixture_build_ms: &[(usize, f64)],
) -> Result<String, String> {
    let row_values: Vec<serde_json::Value> = rows
        .iter()
        .map(|row| {
            let phases: serde_json::Map<String, serde_json::Value> = row
                .phases
                .iter()
                .map(|(name, p50_ms, p95_ms)| {
                    (
                        (*name).to_string(),
                        serde_json::json!({ "p50_ms": p50_ms, "p95_ms": p95_ms }),
                    )
                })
                .collect();
            serde_json::json!({
                "size": row.size,
                "phase": row.phase,
                "repetitions": row.repetitions,
                "selected": row.selected,
                "regime": row.regime,
                "processes": row.processes,
                "preparation_p50_ms": row.preparation_p50_ms,
                "preparation_p95_ms": row.preparation_p95_ms,
                "external_p50_ms": row.external_p50_ms,
                "external_p95_ms": row.external_p95_ms,
                "cpu_p50_ms": row.cpu_p50_ms,
                "cpu_p95_ms": row.cpu_p95_ms,
                "rss_p50_kib": row.rss_p50_kib,
                "rss_p95_kib": row.rss_p95_kib,
                "io_read_p50_bytes": row.io_read_p50_bytes,
                "io_read_p95_bytes": row.io_read_p95_bytes,
                "io_write_p50_bytes": row.io_write_p50_bytes,
                "io_write_p95_bytes": row.io_write_p95_bytes,
                "io_rchar_p50_bytes": row.io_rchar_p50_bytes,
                "io_rchar_p95_bytes": row.io_rchar_p95_bytes,
                "io_wchar_p50_bytes": row.io_wchar_p50_bytes,
                "io_wchar_p95_bytes": row.io_wchar_p95_bytes,
                "resources_status": row.resources_status,
                "comparisons": row.counts.total_comparisons(),
                "reads": row.counts.total_reads(),
                "counts": {
                    "explain_calls": row.counts.explain_calls,
                    "claim_reads": row.counts.claim_reads,
                    "own_claim_reads": row.counts.own_claim_reads,
                    "task_revision_calls": row.counts.task_revision_calls,
                    "reused_claim_reads": row.counts.reused_claim_reads,
                    "reused_task_revision_reads": row.counts.reused_task_revision_reads,
                    "revalidation_claim_reads": row.counts.revalidation_claim_reads,
                    "revalidation_task_revision_reads": row.counts.revalidation_task_revision_reads,
                    "report_cross_comparisons": row.counts.report_cross_comparisons,
                    "candidates_built": row.counts.candidates_built,
                    "rank_comparisons": row.counts.rank_comparisons,
                    "why_sort_comparisons": row.counts.why_sort_comparisons,
                    "why_rank_scan_visits": row.counts.why_rank_scan_visits,
                    "authority_lookup_comparisons": row.counts.authority_lookup_comparisons,
                    "claim_attempts": row.counts.claim_attempts,
                    "capsule_deliveries": row.counts.capsule_deliveries,
                },
                "phases_ms": phases,
            })
        })
        .collect();
    let race_values: Vec<serde_json::Value> = races
        .iter()
        .map(|race| {
            serde_json::json!({
                "size": race.size,
                "processes": race.processes,
                "waves": race.waves,
                "exclusivity": "ok",
                "claimed_per_wave": race.claimed_per_wave,
                "skipped_total": race.skipped_total,
                "wave_wall_p50_ms": race.wave_wall_p50_ms,
                "wave_wall_p95_ms": race.wave_wall_p95_ms,
                "claim_p50_ms": race.claim_p50_ms,
                "claim_p95_ms": race.claim_p95_ms,
                "claim_cpu_p50_ms": race.claim_cpu_p50_ms,
                "claim_cpu_p95_ms": race.claim_cpu_p95_ms,
                "claim_rss_p50_kib": race.claim_rss_p50_kib,
                "claim_rss_p95_kib": race.claim_rss_p95_kib,
                "claim_io_read_p50_bytes": race.claim_io_read_p50_bytes,
                "claim_io_read_p95_bytes": race.claim_io_read_p95_bytes,
                "claim_io_write_p50_bytes": race.claim_io_write_p50_bytes,
                "claim_io_write_p95_bytes": race.claim_io_write_p95_bytes,
                "claim_io_rchar_p50_bytes": race.claim_io_rchar_p50_bytes,
                "claim_io_rchar_p95_bytes": race.claim_io_rchar_p95_bytes,
                "claim_io_wchar_p50_bytes": race.claim_io_wchar_p50_bytes,
                "claim_io_wchar_p95_bytes": race.claim_io_wchar_p95_bytes,
                "resources_status": race.resources_status,
            })
        })
        .collect();
    let fixture_build_values: serde_json::Map<String, serde_json::Value> = fixture_build_ms
        .iter()
        .map(|(size, ms)| (size.to_string(), serde_json::json!(ms)))
        .collect();
    let document = serde_json::json!({
        "revision": GIT_REVISION,
        "profile": BUILD_PROFILE,
        "seed": cli.seed,
        "sizes": cli.sizes,
        "repetitions": cli.repetitions,
        "warmup": cli.warmup,
        "processes": cli.processes,
        "percentile": "linear-interpolation (type 7)",
        "corpus": CORPUS_DESCRIPTION,
        "args": args,
        "fixture_build_ms": fixture_build_values,
        "cold_notice": "page-cache cold NOT_RUN (cache purge requires privileges); cold_process is process-cold only",
        "rows": row_values,
        "race": race_values,
    });
    serde_json::to_string_pretty(&document).map_err(|error| format!("serialize baseline: {error}"))
}

fn run_cli(args: &[String]) -> AppResult<()> {
    let cli = parse_args(args)?;
    let mut rows = Vec::new();
    let mut races = Vec::new();
    let mut fixture_build_ms: Vec<(usize, f64)> = Vec::new();
    for size in &cli.sizes {
        let build_started = Instant::now();
        let fixture = build_fixture(*size, cli.seed)?;
        fixture_build_ms.push((*size, build_started.elapsed().as_secs_f64() * 1_000.0));
        let size_rows = measure_size(&fixture, &cli)?;
        rows.extend(size_rows);
        let (cold_rows, race) = run_race_tranche(&fixture, &cli)?;
        rows.extend(cold_rows);
        races.push(race);
        if let Err(error) = fs::remove_dir_all(&fixture.root) {
            eprintln!(
                "warning: cleanup {} failed: {error}",
                fixture.root.display()
            );
        }
    }
    if cli.json {
        let text = render_json(&cli, args, &rows, &races, &fixture_build_ms)?;
        println!("{text}");
    } else {
        print!(
            "{}",
            render_text(&cli, args, &rows, &races, &fixture_build_ms)
        );
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|arg| arg == "--worker-claim") {
        match run_worker(&args) {
            Ok(()) => {}
            Err(message) => {
                eprintln!("error: {message}");
                process::exit(1);
            }
        }
        return;
    }
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{USAGE}");
        return;
    }
    match run_cli(&args) {
        Ok(()) => {}
        Err(AppError::Usage(message)) => {
            eprintln!("{message}\n\n{USAGE}");
            process::exit(2);
        }
        Err(AppError::Failure(message)) => {
            eprintln!("error: {message}");
            process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_f64_uses_type7_interpolation() {
        assert_eq!(percentile_f64(&[10.0, 0.0], 50.0), 5.0);
        assert_eq!(percentile_f64(&[0.0, 10.0], 95.0), 9.5);
        assert_eq!(percentile_f64(&[7.0], 95.0), 7.0);
        assert_eq!(percentile_f64(&[], 50.0), 0.0);
    }

    #[test]
    fn proc_parsers_extract_rss_and_block_io() {
        assert_eq!(
            parse_vm_rss_kib("Name:\tx\nVmRSS:\t  1234 kB\nVmSize:\t 9999 kB\n"),
            Some(1234)
        );
        assert_eq!(parse_vm_rss_kib("VmSize:\t 9999 kB\n"), None);
        assert_eq!(
            parse_proc_io("rchar: 10\nwchar: 20\nread_bytes: 4096\nwrite_bytes: 8192\n"),
            Some((4096, 8192, 10, 20))
        );
        assert_eq!(parse_proc_io("rchar: 10\n"), None);
        // utime/stime are fields 14/15, after the parenthesised comm.
        assert_eq!(
            parse_proc_stat_cpu_ticks("123 (next claim) R 1 2 3 4 5 6 7 8 9 10 30 40 50\n"),
            Some((30, 40))
        );
    }

    #[test]
    fn resource_p50_p95_is_not_run_when_any_sample_lacks_the_field() {
        assert_eq!(
            resource_p50_p95(&[Some(10_u64), Some(20_u64)]),
            Some((15.0, 19.5))
        );
        assert_eq!(resource_p50_p95(&[Some(10_u64), None]), None);
    }

    fn parse_ok(args: &[String]) -> Cli {
        match parse_args(args) {
            Ok(cli) => cli,
            Err(_) => panic!("parse_args unexpectedly failed"),
        }
    }

    #[test]
    fn processes_flag_defaults_to_one_and_rejects_zero() {
        let args: Vec<String> = ["--seed", "5"].iter().map(ToString::to_string).collect();
        let cli = parse_ok(&args);
        assert_eq!(cli.processes, 1);
        let args: Vec<String> = ["--processes", "20"]
            .iter()
            .map(ToString::to_string)
            .collect();
        let cli = parse_ok(&args);
        assert_eq!(cli.processes, 20);
        let args: Vec<String> = ["--processes", "0"]
            .iter()
            .map(ToString::to_string)
            .collect();
        assert!(parse_args(&args).is_err());
    }

    #[test]
    fn worker_instr_json_round_trips_counts() {
        let mut instr = NextInstrumentation::default();
        instr.explain_calls = 7;
        instr.claim_reads = 3;
        instr.rank_comparisons = 11;
        instr.claim_attempt_duration = Duration::from_millis(2);
        let value = instr_json(&instr);
        let restored = instr_from_json(&value).expect("round trip");
        assert_eq!(Counts::from(&restored), Counts::from(&instr));
        assert_eq!(restored.claim_attempt_duration, Duration::from_millis(2));
    }
}
