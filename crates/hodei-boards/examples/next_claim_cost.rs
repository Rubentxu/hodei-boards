//! HDB-111 reproducible cost baseline for next-work selection.
//!
//! Measures, per corpus size, the pure report crossing
//! (`build_next_candidates`), ranking, collection/preview
//! (`explain_task` over the live claim store, split into claim
//! reads, task-revision reads and pure eligibility), and
//! `claim_next` in the success, contention and resumption
//! scenarios. Fixture garbage collection (resetting claim records
//! and pre-claiming scenario reservations) always runs outside
//! the measured tranche. Compilation is likewise separate: build
//! first, then run the produced binary.
//!
//! Reproduction (from the repository root):
//!
//! ```text
//! cargo build --offline --release --example next_claim_cost
//! bin="$(cargo metadata --format-version 1 --no-deps | jq -r .target_directory)/release/examples/next_claim_cost"
//! "$bin" --sizes 100,1000,10000 --repetitions 11 --warmup 1 --seed 111111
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

use std::cell::RefCell;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::rc::Rc;
use std::time::{Duration, Instant};

use hodei_boards::build_info::{BUILD_PROFILE, GIT_REVISION};
use hodei_boards::task_claims::{
    build_next_candidates, build_next_candidates_with_instrumentation, claim_next,
    claim_next_with_instrumentation, claim_task, preview_next, preview_next_with_instrumentation,
    rank_next_candidates, rank_next_candidates_with_instrumentation, NextCandidate,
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

const USAGE: &str = "Usage: next_claim_cost [options]\n\nOptions:\n  --sizes <csv>        Corpus sizes (default 100,1000,10000)\n  --repetitions <n>    Measured repetitions per row, >= 1 (default 11)\n  --warmup <n>         Unmeasured warmup runs per row (default 1)\n  --seed <n>           Corpus seed (default 111111)\n  --json               Emit one JSON object instead of text rows\n  -h, --help           Print this help and exit\n";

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
            "--json" => cli.json = true,
            other => {
                return Err(AppError::Usage(format!("unknown argument '{other}'")));
            }
        }
        index += 1;
    }
    Ok(cli)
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
    external_p50_ms: f64,
    external_p95_ms: f64,
    counts: Counts,
    phases: Vec<(&'static str, f64, f64)>,
}

/// Linear-interpolation percentile (type 7) over ascending
/// durations: rank `p/100 * (n - 1)`, interpolating between the
/// bracketing order statistics.
fn percentile_ms(durations: &[Duration], percent: f64) -> f64 {
    if durations.is_empty() {
        return 0.0;
    }
    let mut sorted: Vec<Duration> = durations.to_vec();
    sorted.sort();
    if sorted.len() == 1 {
        return sorted[0].as_secs_f64() * 1_000.0;
    }
    let rank = (percent / 100.0) * (sorted.len() - 1) as f64;
    let low = rank.floor() as usize;
    let high = rank.ceil() as usize;
    if low == high {
        return sorted[low].as_secs_f64() * 1_000.0;
    }
    let fraction = rank - low as f64;
    let low_secs = sorted[low].as_secs_f64();
    let high_secs = sorted[high].as_secs_f64();
    (low_secs + (high_secs - low_secs) * fraction) * 1_000.0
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

/// Runs warmup iterations (discarded), then measured repetitions.
/// `setup` (fixture reset and scenario pre-claims) runs before
/// every iteration outside the timed tranche; only `run` is timed
/// externally.
fn collect_samples<F, G>(
    warmup: usize,
    repetitions: usize,
    mut setup: F,
    mut run: G,
) -> Result<Vec<Sample>, String>
where
    F: FnMut() -> Result<(), String>,
    G: FnMut() -> Result<Sample, String>,
{
    for _ in 0..warmup {
        setup()?;
        run()?;
    }
    let mut samples = Vec::with_capacity(repetitions);
    for _ in 0..repetitions {
        setup()?;
        let started = Instant::now();
        let mut sample = run()?;
        sample.external = started.elapsed();
        samples.push(sample);
    }
    Ok(samples)
}

fn make_row(size: usize, phase: &'static str, samples: &[Sample]) -> Result<Row, String> {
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
    Ok(Row {
        size,
        phase,
        repetitions: samples.len(),
        selected: first.selected.clone(),
        external_p50_ms,
        external_p95_ms,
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

    // Pure report crossing over in-memory tasks and reports.
    {
        let samples = collect_samples(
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
                Ok(Sample {
                    external: Duration::ZERO,
                    instr,
                    selected: candidates
                        .first()
                        .map(|candidate| candidate.task_id.clone()),
                })
            },
        )?;
        rows.push(make_row(size, "build_next_candidates", &samples)?);
    }

    // Pure ranking; the candidate clone is fixture preparation in
    // setup, outside the measured tranche.
    {
        let prepared: Rc<RefCell<Option<Vec<NextCandidate>>>> = Rc::new(RefCell::new(None));
        let setup_prepared = Rc::clone(&prepared);
        let pure_candidates = &fixture.pure_candidates;
        let samples = collect_samples(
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
                    Ok(Sample {
                        external: Duration::ZERO,
                        instr,
                        selected: ranked.first().map(|candidate| candidate.task_id.clone()),
                    })
                }
            },
        )?;
        rows.push(make_row(size, "rank_next_candidates", &samples)?);
    }

    // Collection and preview against the live claim store.
    {
        reset_claims(&fixture.root)?;
        let samples = collect_samples(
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
                Ok(Sample {
                    external: Duration::ZERO,
                    instr,
                    selected: selection
                        .selected
                        .as_ref()
                        .map(|candidate| candidate.task_id.clone()),
                })
            },
        )?;
        rows.push(make_row(size, "preview_next", &samples)?);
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
        let samples = collect_samples(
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
                Ok(Sample {
                    external: Duration::ZERO,
                    instr,
                    selected: outcome_selection(&outcome),
                })
            },
        )?;
        rows.push(make_row(size, scenario.phase_name(), &samples)?);
    }

    Ok(rows)
}

fn header_lines(cli: &Cli, args: &[String]) -> Vec<String> {
    vec![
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
        "percentile: linear-interpolation (type 7)".to_string(),
        format!("corpus: {CORPUS_DESCRIPTION}"),
        format!("args: {}", args.join(" ")),
        "fixture_gc: outside measured tranche".to_string(),
        "compilation: separate (build the example before running it)".to_string(),
    ]
}

fn render_text(cli: &Cli, args: &[String], rows: &[Row]) -> String {
    let mut out = String::new();
    for line in header_lines(cli, args) {
        out.push_str(&line);
        out.push('\n');
    }
    for row in rows {
        let counts = &row.counts;
        out.push_str(&format!(
            "\nsize={} phase={} repetitions={} selected={}\n  external_p50_ms={:.3} external_p95_ms={:.3}\n  comparisons={} reads={} explain_calls={} claim_reads={} own_claim_reads={} task_revision_calls={} reused_claim_reads={} reused_task_revision_reads={} revalidation_claim_reads={} revalidation_task_revision_reads={}\n  report_cross_comparisons={} candidates_built={} rank_comparisons={} why_sort_comparisons={} why_rank_scan_visits={} authority_lookup_comparisons={}\n  claim_attempts={} capsule_deliveries={}\n",
            row.size,
            row.phase,
            row.repetitions,
            row.selected.as_deref().unwrap_or("-"),
            row.external_p50_ms,
            row.external_p95_ms,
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
    out
}

fn render_json(cli: &Cli, args: &[String], rows: &[Row]) -> Result<String, String> {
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
                "external_p50_ms": row.external_p50_ms,
                "external_p95_ms": row.external_p95_ms,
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
    let document = serde_json::json!({
        "revision": GIT_REVISION,
        "profile": BUILD_PROFILE,
        "seed": cli.seed,
        "sizes": cli.sizes,
        "repetitions": cli.repetitions,
        "warmup": cli.warmup,
        "percentile": "linear-interpolation (type 7)",
        "corpus": CORPUS_DESCRIPTION,
        "args": args,
        "rows": row_values,
    });
    serde_json::to_string_pretty(&document).map_err(|error| format!("serialize baseline: {error}"))
}

fn run_cli(args: &[String]) -> AppResult<()> {
    let cli = parse_args(args)?;
    let mut rows = Vec::new();
    for size in &cli.sizes {
        let fixture = build_fixture(*size, cli.seed)?;
        let size_rows = measure_size(&fixture, &cli)?;
        rows.extend(size_rows);
        if let Err(error) = fs::remove_dir_all(&fixture.root) {
            eprintln!(
                "warning: cleanup {} failed: {error}",
                fixture.root.display()
            );
        }
    }
    if cli.json {
        let text = render_json(&cli, args, &rows)?;
        println!("{text}");
    } else {
        print!("{}", render_text(&cli, args, &rows));
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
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
